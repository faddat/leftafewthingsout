//! Bounded GPU screening only. Lease allocation travels through an existing local Iroh tunnel.
mod backend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CAP: u64 = 512;
#[derive(Default, Serialize, Deserialize)]
struct State {
    lease: Option<Value>,
    next: u64,
    hub: String,
    peer: String,
}
fn save(path: &Path, s: &State) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec(s)?)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    // Persist the directory entry as well as the checkpoint contents.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn event(dir: &Path, value: Value) -> Result<()> {
    let line = serde_json::to_string(&value)?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))?;
    writeln!(f, "{line}")?;
    f.sync_data()?;
    println!("{line}");
    Ok(())
}
fn lease(addr: SocketAddr, peer: &str, span: u64) -> Result<Value> {
    let body = json!({"task":"oeis-a085053","peer":peer,"span":span}).to_string();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    write!(stream,"POST /work/lease HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body)?;
    let mut bytes = Vec::new();
    stream.take(1048577).read_to_end(&mut bytes)?;
    if bytes.len() > 1048576 {
        return Err("oversized hub response".into());
    }
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("invalid HTTP response")?;
    let header = std::str::from_utf8(&bytes[..split])?;
    if header
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        != Some("200")
    {
        return Err("hub refused lease".into());
    }
    if header.to_ascii_lowercase().contains("transfer-encoding:") {
        return Err("unsupported transfer encoding".into());
    }
    Ok(serde_json::from_slice(&bytes[split + 4..])?)
}
fn bounds(l: &Value) -> Result<(u64, u64)> {
    let lo = l["start"].as_u64().ok_or("missing start")?;
    let hi = l["end"].as_u64().ok_or("missing end")?;
    if l["ok"] != true
        || l["task"] != "oeis-a085053"
        || l["lease_id"].is_null()
        || lo < 2
        || hi <= lo
        || hi - 1 > (u64::MAX - 1) / CAP
    {
        return Err("invalid lease or unsafe arithmetic bounds".into());
    }
    Ok((lo, hi))
}
fn backoff() {
    let mut cooling = false;
    let mut polls = 0u64;
    loop {
        let thermal = backend::thermal();
        match thermal {
            Some(0) => return,
            Some(1) if !cooling => {
                thread::sleep(Duration::from_millis(500));
                return;
            }
            _ => cooling = true,
        }
        if polls % 12 == 0 {
            eprintln!("GPU paused: thermal state {thermal:?}; waiting for nominal/cool telemetry");
        }
        thread::sleep(Duration::from_secs(5));
        polls = polls.wrapping_add(1);
    }
}
fn number(name: &str, default: u64) -> Result<u64> {
    match env::var(name) {
        Ok(s) => Ok(s.parse()?),
        Err(_) => Ok(default),
    }
}
fn main() -> Result<()> {
    if env::args().nth(1).as_deref() != Some("run") {
        println!("lts-gpu run\nLTS_HUB=http://127.0.0.1:7420 (existing Iroh tunnel)\nLTS_STATE=gpu-state LTS_PEER=rust-gpu LTS_SPAN=100000 LTS_GPU_BATCH=1024\nScreens A085053 only through k<=min(n,512); writes unverified candidates locally. No submissions.");
        return Ok(());
    }
    let hub = env::var("LTS_HUB").unwrap_or_else(|_| "http://127.0.0.1:7420".into());
    let addr: SocketAddr = hub
        .strip_prefix("http://")
        .ok_or("HTTP loopback address required")?
        .parse()?;
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err("hub must be a literal loopback address with a nonzero port".into());
    }
    let peer = env::var("LTS_PEER").unwrap_or_else(|_| "rust-gpu".into());
    let dir = env::var_os("LTS_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| "gpu-state".into());
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("gpu.lock"))?;
    unsafe extern "C" {
        fn flock(fd: i32, op: i32) -> i32;
    }
    use std::os::fd::AsRawFd;
    if unsafe { flock(lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // Match CPU `lts-worker lease` exactly: shared filename, nontruncating
    // writable descriptor, LOCK_EX | LOCK_NB; hold both descriptors until exit.
    let lease_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lease.lock"))?;
    if unsafe { flock(lease_lock.as_raw_fd(), 2 | 4) } != 0 {
        return Err(format!(
            "state directory is already in use by a lease worker: {}",
            std::io::Error::last_os_error()
        )
        .into());
    }
    let span = number("LTS_SPAN", 100000)?.clamp(1000, 500000000);
    let batch = number("LTS_GPU_BATCH", 1024)?.clamp(1, 16384);
    let path = dir.join("lease.json");
    let mut state: State = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        State {
            hub: hub.clone(),
            peer: peer.clone(),
            ..State::default()
        }
    };
    if state.hub != hub || state.peer != peer {
        return Err(
            "resume hub or peer changed: use original settings or a fresh state directory".into(),
        );
    }
    backoff();
    let gpu = backend::Gpu::new()?;
    loop {
        backoff();
        if state.lease.is_none() {
            let l = lease(addr, &peer, span)?;
            state.next = bounds(&l)?.0;
            state.lease = Some(l);
            save(&path, &state)?;
        }
        let l = state.lease.as_ref().ok_or("missing lease")?;
        let (lo, hi) = bounds(l)?;
        if state.next < lo || state.next > hi {
            return Err("invalid resume cursor".into());
        }
        while state.next < hi {
            backoff();
            let start = state.next;
            let count = (hi - start).min(batch) as usize;
            let dispatch = std::time::Instant::now();
            let flags = gpu.screen(start, count, CAP)?;
            let gpu_elapsed = dispatch.elapsed();
            if flags.len() != count || flags.iter().any(|v| *v > 1) {
                return Err("invalid GPU output".into());
            }
            for (i, flag) in flags.into_iter().enumerate() {
                if flag == 1 {
                    event(
                        &dir,
                        json!({"event":"gpu_screen_candidate","task":"oeis-a085053","n":start+i as u64,"screened_k_limit":CAP,"full_predicate_verified":false,"requires_independent_verification":true,"lease_id":l["lease_id"]}),
                    )?;
                }
            }
            state.next = start + count as u64;
            save(&path, &state)?;
            // Brief compositor yield; the next iteration checks pressure before
            // submitting another dispatch rather than imposing a fixed duty cap.
            thread::sleep((gpu_elapsed / 999).min(Duration::from_millis(10)));
        }
        event(
            &dir,
            json!({"event":"lease_screen_complete","lease":l,"k_limit":CAP,"full_predicate_verified":false}),
        )?;
        state.lease = None;
        save(&path, &state)?;
    }
}
