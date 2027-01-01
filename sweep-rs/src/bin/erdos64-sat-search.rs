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

fn combinations<F: FnMut(&[usize]) -> std::io::Result<()>>(
    values: &[usize],
    k: usize,
    mut emit: F,
) -> std::io::Result<()> {
    if k > values.len() {
        return Ok(());
    }
    if k == 0 {
        return emit(&[]);
    }
    let mut indices: Vec<_> = (0..k).collect();
    // Reuse one buffer; only the lexicographic successor suffix changes.
    let mut selected = values[..k].to_vec();
    loop {
        emit(&selected)?;
        let Some(i) = (0..k).rev().find(|&i| indices[i] != i + values.len() - k) else {
            break;
        };
        indices[i] += 1;
        selected[i] = values[indices[i]];
        for j in i + 1..k {
            indices[j] = indices[j - 1] + 1;
            selected[j] = values[indices[j]];
        }
    }
    Ok(())
}

fn write_cnf(n: usize, path: &Path) -> Result<()> {
    // Enforce the CLI's supported bound before arithmetic or literal allocation.
    if !(4..=60).contains(&n) {
        return Err("vertex count must be in 4..=60".into());
    }
    let variables = n * (n - 1) / 2;
    let clauses = n as u64 * (choose(n - 1, 4) + choose(n - 1, n - 3)) + 3 * choose(n, 4);
    let mut out = BufWriter::new(File::create(path)?);
    writeln!(out, "p cnf {variables} {clauses}")?;
    // At n<=60 there are at most 1770 variables. Cache their ASCII encodings
    // once, rather than formatting each literal in millions of clauses.
    let positive: Vec<Vec<u8>> = (0..=variables)
        .map(|x| format!("{x} ").into_bytes())
        .collect();
    let negative: Vec<Vec<u8>> = (0..=variables)
        .map(|x| format!("-{x} ").into_bytes())
        .collect();
    let mut clause = Vec::with_capacity(n * 6 + 2);
    for v in 0..n {
        let neighbors: Vec<_> = (0..n).filter(|&u| u != v).map(|u| var(n, v, u)).collect();
        combinations(&neighbors, 4, |c| {
            clause.clear();
            for &x in c {
                clause.extend_from_slice(&negative[x]);
            }
            clause.extend_from_slice(b"0\n");
            out.write_all(&clause)
        })?;
        combinations(&neighbors, n - 3, |c| {
            clause.clear();
            for &x in c {
                clause.extend_from_slice(&positive[x]);
            }
            clause.extend_from_slice(b"0\n");
            out.write_all(&clause)
        })?;
    }
    combinations(&(0..n).collect::<Vec<_>>(), 4, |v| {
        let (a, b, c, d) = (v[0], v[1], v[2], v[3]);
        for cycle in [[a, b, c, d], [a, c, b, d], [a, b, d, c]] {
            clause.clear();
            for i in 0..4 {
                clause.extend_from_slice(&negative[var(n, cycle[i], cycle[(i + 1) % 4])]);
            }
            clause.extend_from_slice(b"0\n");
            out.write_all(&clause)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    fn temp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("erdos64-{}-{tag}.cnf", std::process::id()))
    }
    #[test]
    fn exhaustive_combinations() {
        for n in 0..=9 {
            for k in 0..=n + 1 {
                let values: Vec<_> = (0..n).map(|i| i * 7 + 3).collect();
                let mut actual = vec![];
                combinations(&values, k, |c| {
                    actual.push(c.to_vec());
                    Ok(())
                })
                .unwrap();
                let mut expected: Vec<Vec<usize>> = (0usize..1usize << n)
                    .filter(|m| m.count_ones() as usize == k)
                    .map(|m| {
                        (0..n)
                            .filter(|i| m & (1 << i) != 0)
                            .map(|i| values[i])
                            .collect()
                    })
                    .collect();
                expected.sort();
                assert_eq!(actual, expected, "n={n} k={k}");
            }
        }
    }
    #[test]
    fn cnf_accepts_petersen_and_rejects_invalid_graphs() {
        fn accepts(n: usize, edges: &[(usize, usize)]) -> bool {
            let p = temp(&format!("check-{n}"));
            write_cnf(n, &p).unwrap();
            let text = fs::read_to_string(&p).unwrap();
            fs::remove_file(p).unwrap();
            let lines: Vec<_> = text.lines().collect();
            let hdr: Vec<_> = lines[0].split_whitespace().collect();
            assert_eq!(hdr[3].parse::<usize>().unwrap(), lines.len() - 1);
            let set: std::collections::HashSet<_> =
                edges.iter().map(|&(a, b)| var(n, a, b)).collect();
            lines[1..].iter().all(|line| {
                line.split_whitespace()
                    .map(|x| x.parse::<i64>().unwrap())
                    .take_while(|&x| x != 0)
                    .any(|x| set.contains(&(x.unsigned_abs() as usize)) == (x > 0))
            })
        }
        let mut p = vec![];
        for i in 0..5 {
            p.push((i, (i + 1) % 5));
            p.push((i, i + 5));
            p.push((i + 5, ((i + 2) % 5) + 5));
        }
        assert!(accepts(10, &p));
        p.pop();
        assert!(!accepts(10, &p));
        let k4: Vec<_> = (0..4)
            .flat_map(|a| (a + 1..4).map(move |b| (a, b)))
            .collect();
        assert!(!accepts(4, &k4));
    }
    #[test]
    fn excessive_literal_preallocation_is_rejected() {
        let path = temp("invalid-bound");
        assert!(write_cnf(usize::MAX, &path).is_err());
        assert!(write_cnf(61, &path).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn callback_error_is_preserved() {
        let mut count = 0;
        let result = combinations(&[1, 2, 3, 4, 5], 3, |_| {
            count += 1;
            if count == 3 {
                Err(std::io::Error::other("stop"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(count, 3);
    }
    #[test]
    #[ignore = "manual local throughput measurement"]
    fn throughput_benchmark() {
        let values: Vec<_> = (0..59).collect();
        let start = Instant::now();
        let mut checksum = 0usize;
        for _ in 0..10 {
            combinations(&values, 4, |c| {
                checksum = checksum.wrapping_add(std::hint::black_box(c).iter().sum::<usize>());
                Ok(())
            })
            .unwrap();
        }
        println!(
            "combination_ms={:.3} checksum={checksum}",
            start.elapsed().as_secs_f64() * 1000.
        );
        let p = temp("bench");
        let start = Instant::now();
        for _ in 0..3 {
            write_cnf(32, &p).unwrap();
        }
        let bytes = fs::metadata(&p).unwrap().len();
        fs::remove_file(p).unwrap();
        println!(
            "cnf_ms={:.3} bytes_per_run={bytes}",
            start.elapsed().as_secs_f64() * 1000.
        );
    }
}
