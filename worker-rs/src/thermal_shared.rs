//! Optional same-user, host-wide cooldown latch. Local thermal control remains
//! the fallback if configuration or filesystem coordination is unavailable.
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Once,
    },
};

fn private_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    // SAFETY: `libc::geteuid` has no preconditions or pointer arguments and always succeeds.
    let euid = unsafe { libc::geteuid() };
    if !metadata.is_file() || metadata.uid() != euid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "thermal state files must be regular, owned by this user, and private (0600)",
        ));
    }
    Ok(())
}

fn coordinate(
    dir: &Path,
    temp: Option<u32>,
    local_was_hot: bool,
    unpublished_hot: bool,
) -> io::Result<bool> {
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LTS_THERMAL_STATE_DIR must be absolute",
        ));
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let metadata = fs::symlink_metadata(dir)?;
    // SAFETY: `libc::geteuid` has no preconditions or pointer arguments and always succeeds.
    let euid = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != euid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "thermal directory must be a real directory owned by this user with mode 0700",
        ));
    }
    // A separate persistent lock inode survives atomic replacement of state.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir.join("cooldown.lock"))?;
    private_file(&lock)?;
    // Avoid blocking checkpoints behind a stuck peer; caller falls back locally.
    // SAFETY: `lock` is an open, owned `File` whose descriptor remains valid for this call.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let state_path = dir.join("cooldown.state");
    let previous = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&state_path)
    {
        Ok(file) => {
            private_file(&file)?;
            let mut text = String::new();
            file.take(16).read_to_string(&mut text)?;
            match text.as_str() {
                "hot\n" => Some(true),
                "cool\n" => Some(false),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid shared thermal state",
                    ))
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let was_hot = previous.unwrap_or(local_was_hot) || unpublished_hot;
    // Shared state is authoritative: a peer that missed the cool sample must
    // still resume after another peer observed the common cooldown threshold.
    let hot = temp
        .map(|t| t >= if was_hot { 72_000 } else { 82_000 })
        .unwrap_or(was_hot);
    if previous != Some(hot) {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let temporary = dir.join(format!(
            ".cooldown.{}.{}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        let result = (|| -> io::Result<()> {
            output.write_all(if hot { b"hot\n" } else { b"cool\n" })?;
            output.sync_all()?;
            fs::rename(&temporary, &state_path)?;
            File::open(dir)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
    }
    // Dropping the lock file releases flock, including every error return.
    Ok(hot)
}

pub fn cooldown(temp: Option<u32>, local_was_hot: bool, fallback: bool) -> bool {
    if !cfg!(target_os = "linux") {
        return fallback;
    }
    let Some(directory) = env::var_os("LTS_THERMAL_STATE_DIR") else {
        return fallback;
    };
    static UNPUBLISHED_HOT: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if temp.is_some_and(|t| t >= 82_000) {
        UNPUBLISHED_HOT.store(true, Ordering::Relaxed);
    }
    match coordinate(
        Path::new(&directory),
        temp,
        local_was_hot,
        UNPUBLISHED_HOT.load(Ordering::Relaxed),
    ) {
        Ok(hot) => {
            UNPUBLISHED_HOT.store(false, Ordering::Relaxed);
            hot
        }
        Err(error) => {
            // Lock contention is transient; retry on the next cached sample.
            if error.kind() != io::ErrorKind::WouldBlock {
                static WARN: Once = Once::new();
                WARN.call_once(|| eprintln!("shared thermal cooldown unavailable ({error}); retaining local thermal guard"));
            }
            fallback
        }
    }
}
