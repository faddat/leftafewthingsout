//! Cubic/no-C4 SAT encoding. Higher power-of-two cycles were unimplemented in
//! the Python source; a satisfying graph is a candidate, never a counterexample.
use std::{collections::HashMap, error::Error, fs::{self, File}, io::{BufWriter, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, thread, time::{Duration, Instant}};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn var(n: usize, mut i: usize, mut j: usize) -> usize {
    if i > j { std::mem::swap(&mut i, &mut j); }
    i * (2 * n - i - 1) / 2 + j - i
}

fn choose(n: usize, k: usize) -> u64 {
    if k > n { return 0; }
    let k = k.min(n - k);
    (0..k).fold(1u64, |a, i| a * (n - i) as u64 / (i + 1) as u64)
}

fn combinations<F: FnMut(&[usize]) -> std::io::Result<()>>(values: &[usize], k: usize, mut emit: F) -> std::io::Result<()> {
    if k > values.len() { return Ok(()); }
    if k == 0 { return emit(&[]); }
    let mut indices: Vec<_> = (0..k).collect();
    loop {
        let selected: Vec<_> = indices.iter().map(|&i| values[i]).collect();
        emit(&selected)?;
        let Some(i) = (0..k).rev().find(|&i| indices[i] != i + values.len() - k) else { break; };
        indices[i] += 1;
        for j in i + 1..k { indices[j] = indices[j - 1] + 1; }
    }
    Ok(())
}

fn write_cnf(n: usize, path: &Path) -> Result<()> {
    let variables = n * (n - 1) / 2;
    let clauses = n as u64 * (choose(n - 1, 4) + choose(n - 1, n - 3)) + 3 * choose(n, 4);
    let mut out = BufWriter::new(File::create(path)?);
    writeln!(out, "p cnf {variables} {clauses}")?;
    for v in 0..n {
        let neighbors: Vec<_> = (0..n).filter(|&u| u != v).map(|u| var(n, v, u)).collect();
        combinations(&neighbors, 4, |c| {
            for x in c { write!(out, "-{x} ")?; }
            writeln!(out, "0")
        })?;
        combinations(&neighbors, n - 3, |c| {
            for x in c { write!(out, "{x} ")?; }
            writeln!(out, "0")
        })?;
    }
    combinations(&(0..n).collect::<Vec<_>>(), 4, |v| {
        let (a, b, c, d) = (v[0], v[1], v[2], v[3]);
        for cycle in [[a,b,c,d], [a,c,b,d], [a,b,d,c]] {
            for i in 0..4 { write!(out, "-{} ", var(n, cycle[i], cycle[(i + 1) % 4]))?; }
            writeln!(out, "0")?;
        }
        Ok(())
    })?;
    out.flush()?;
    println!("n={n}: {variables} variables, {clauses} clauses (degree + no 4-cycle)");
    Ok(())
}

fn solve(solver: &str, cnf: &Path, solution: &Path, timeout: u64) -> Result<Option<bool>> {
    let mut command = Command::new(solver);
    command.arg(cnf).stdin(Stdio::null()).stdout(File::create(solution)?).stderr(Stdio::inherit());
    #[cfg(unix)] {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => { eprintln!("SAT solver {solver:?} is not installed"); return Ok(None); },
        Err(e) => return Err(e.into()),
    };
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return match status.code() { Some(10) => Ok(Some(true)), Some(20) => Ok(Some(false)), _ => Err(format!("solver failed: {status}").into()) };
        }
        if start.elapsed() >= Duration::from_secs(timeout) {
            #[cfg(unix)] unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
            let _ = child.kill();
            child.wait()?;
            eprintln!("SAT solver timed out after {timeout}s");
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn decode_and_validate(path: &Path, n: usize) -> Result<Vec<Vec<bool>>> {
    let mut assignments = HashMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some("v") { continue; }
        for token in tokens {
            let literal: i64 = token.parse()?;
            if literal == 0 { continue; }
            let variable = literal.unsigned_abs() as usize;
            if variable > n * (n - 1) / 2 { return Err("model contains an out-of-range variable".into()); }
            if assignments.insert(variable, literal > 0).is_some_and(|old| old != (literal > 0)) {
                return Err("model contains conflicting literals".into());
            }
        }
    }
    let mut graph = vec![vec![false; n]; n];
    for i in 0..n { for j in i + 1..n {
        let edge = assignments.get(&var(n, i, j)).copied().ok_or("incomplete SAT model")?;
        graph[i][j] = edge;
        graph[j][i] = edge;
    }}
    if graph.iter().any(|row| row.iter().filter(|&&edge| edge).count() != 3) { return Err("SAT model is not cubic".into()); }
    // Two vertices sharing two neighbors give a 4-cycle.
    for i in 0..n { for j in i + 1..n {
        if (0..n).filter(|&k| graph[i][k] && graph[j][k]).take(2).count() == 2 {
            return Err("SAT model contains a 4-cycle".into());
        }
    }}
    Ok(graph)
}

fn main() -> Result<()> {
    let mut vertices = vec![50, 52, 54, 56, 58, 60];
    let mut directory = PathBuf::from(".");
    let mut solver = "kissat".to_string();
    let mut timeout = 300;
    let mut generate_only = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--vertices" => vertices = args.next().ok_or("missing --vertices")?.split(',').map(str::parse).collect::<std::result::Result<_, _>>()?,
            "--output-dir" => directory = args.next().ok_or("missing --output-dir")?.into(),
            "--solver" => solver = args.next().ok_or("missing --solver")?,
            "--timeout" => timeout = args.next().ok_or("missing --timeout")?.parse()?,
            "--generate-only" => generate_only = true,
            "--help" | "-h" => { println!("erdos64-sat-search [--vertices 50,52,54,56,58,60] [--output-dir DIR] [--solver kissat] [--timeout 300] [--generate-only]"); return Ok(()); },
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if vertices.is_empty() || vertices.iter().any(|&n| !(4..=60).contains(&n) || n % 2 != 0) {
        return Err("vertex counts must be even and in 4..=60 (the original search bound)".into());
    }
    if timeout == 0 { return Err("timeout must be positive".into()); }
    fs::create_dir_all(&directory)?;
    println!("Erdos64 cubic/no-C4 SAT candidate generation");
    for n in vertices {
        let cnf = directory.join(format!("erdos64_n{n}.cnf"));
        let solution = directory.join(format!("erdos64_n{n}.sol"));
        write_cnf(n, &cnf)?;
        if generate_only { continue; }
        match solve(&solver, &cnf, &solution, timeout)? {
            Some(true) => {
                let graph = decode_and_validate(&solution, n)?;
                let output = directory.join(format!("erdos64_n{n}.graph.json"));
                fs::write(&output, serde_json::to_vec_pretty(&graph)?)?;
                println!("SAT: cubic graph without 4-cycles saved to {}. Cycles of length 8, 16, and 32 remain unchecked; this is NOT a counterexample.", output.display());
            }
            Some(false) => println!("UNSAT: no cubic graph without 4-cycles on {n} vertices"),
            None => println!("Solver unavailable or timed out for n={n}"),
        }
    }
    Ok(())
}
