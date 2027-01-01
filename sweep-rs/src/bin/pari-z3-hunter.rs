//! PARI/GP subprocess driver. The legacy name is retained; the source had no Z3 jobs.
use lafto_sweep::{log, parent_dir, timestamp};
use std::{error::Error, fs::OpenOptions, io::Write, path::PathBuf, process::{Command, Stdio}, thread, time::Duration};

const JOBS: &[(&str, &str)] = &[
    ("brocard-ramanujan-sweep", include_str!("../../gp/brocard.gp")),
    ("wieferich-wall-sun-sun", include_str!("../../gp/wieferich.gp")),
    ("fermat-factor-and-oeis", include_str!("../../gp/fermat.gp")),
];

fn main() -> Result<(), Box<dyn Error>> {
    let mut path = PathBuf::from("runs/pari_z3.log");
    let mut once = false;
    let mut gp = "gp".to_string();
    let mut stack = "2G".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--once" => once = true,
            "--gp" => gp = args.next().ok_or("--gp requires a binary")?,
            "--stack" => stack = args.next().ok_or("--stack requires a size")?,
            "--help" | "-h" => { println!("pari-z3-hunter [LOG] [--once] [--gp PATH] [--stack 2G]"); return Ok(()); }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}").into()),
            _ => path = PathBuf::from(arg),
        }
    }
    parent_dir(&path)?;
    log(&path, &format!("PARI_Z3_HUNTER_START | ts={}", timestamp()))?;
    loop {
        for (name, script) in JOBS {
            log(&path, &format!("GP_TASK_START | ts={} | task={name}", timestamp()))?;
            let output = OpenOptions::new().create(true).append(true).open(&path)?;
            let mut child = Command::new(&gp).args(["-q", "-s", &stack])
                .stdin(Stdio::piped()).stdout(output.try_clone()?).stderr(output).spawn()?;
            let write_result = (|| -> std::io::Result<()> {
                let mut input = child.stdin.take().expect("piped stdin");
                writeln!(input, "{script}\nquit;")
            })();
            let status = child.wait()?;
            write_result?;
            if !status.success() { return Err(format!("GP task {name} failed: {status}").into()); }
            log(&path, &format!("GP_TASK_DONE | ts={} | task={name}", timestamp()))?;
        }
        if once { return Ok(()); }
        thread::sleep(Duration::from_secs(5));
    }
}
