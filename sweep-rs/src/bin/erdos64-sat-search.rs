//! Cubic/no-C4 SAT encoding. Higher power-of-two cycles were unimplemented in
//! the Python source; a satisfying graph is a candidate, never a counterexample.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::{collections::HashMap, error::Error, fs::{self, File}, io::{BufWriter, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, thread, time::{Duration, Instant}};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn var(n: usize, mut i: usize, mut j: usize) -> usize {
    if i > j { std::mem::swap(&mut i, &mut j); }
    i * (2 * n - i - 1) / 2 + j - i
}

fn choose(n: usize, k: usize) -> u64 {
    if k > n { return 0; }
    let k = k.min(n - k);
    (0..k).fold(1u128, |a, i| a * (n - i) as u128 / (i + 1) as u128) as u64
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

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(pid) {
        if pgid > 1 {
            // SAFETY: `pgid > 1` guarantees `-pgid < -1` (never 0 or -1) and cannot overflow
            // `pid_t`. The caller spawned the child with `process_group(0)` and has not yet
            // reaped it, so `pgid` exclusively identifies this child's process group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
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
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            child.wait()?;
            eprintln!("SAT solver timed out after {timeout}s");
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn decode_and_validate(path: &Path, n: usize) -> Result<Vec<Vec<bool>>> {
    if !(4..=60).contains(&n) {
        return Err("vertex count must be in 4..=60".into());
    }
    let max_var = n * (n - 1) / 2;
    let mut assignments = HashMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some("v") { continue; }
        for token in tokens {
            let literal: i64 = token.parse()?;
            if literal == 0 { continue; }
            let variable = usize::try_from(literal.unsigned_abs())
                .map_err(|_| "model contains an out-of-range variable")?;
            if variable > max_var { return Err("model contains an out-of-range variable".into()); }
            if assignments.insert(variable, literal > 0).is_some_and(|old| old != (literal > 0)) {
                return Err("model contains conflicting literals".into());
            }
        }
    }
    let mut graph = vec![vec![false; n]; n];
    for i in 0..n {
        let (head, tail) = graph.split_at_mut(i + 1);
        let row_i = &mut head[i];
        for (offset, row_j) in tail.iter_mut().enumerate() {
            let j = i + 1 + offset;
            let edge = assignments.get(&var(n, i, j)).copied().ok_or("incomplete SAT model")?;
            row_i[j] = edge;
            row_j[i] = edge;
        }
    }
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
    fn var_is_symmetric_and_bijective_over_edge_indices() {
        for n in 2..=20 {
            let mut seen = std::collections::HashSet::new();
            for i in 0..n {
                for j in i + 1..n {
                    let v1 = var(n, i, j);
                    let v2 = var(n, j, i);
                    assert_eq!(v1, v2);
                    assert!((1..=n * (n - 1) / 2).contains(&v1));
                    assert!(seen.insert(v1), "duplicate variable for n={n} ({i},{j})");
                }
            }
            assert_eq!(seen.len(), n * (n - 1) / 2);
        }
    }

    #[test]
    fn choose_handles_boundaries_and_large_n() {
        assert_eq!(choose(0, 0), 1);
        assert_eq!(choose(0, 1), 0);
        assert_eq!(choose(5, 6), 0);
        assert_eq!(choose(5, 0), 1);
        assert_eq!(choose(5, 5), 1);
        assert_eq!(choose(60, 4), 487_635);
        assert_eq!(choose(60, 30), 118_264_581_564_861_424);
        for n in 1..=20 {
            for k in 1..n {
                assert_eq!(choose(n, k), choose(n - 1, k - 1) + choose(n - 1, k));
            }
        }
    }

    #[test]
    fn write_cnf_rejects_below_lower_bound_and_accepts_four() {
        for invalid in [0, 1, 2, 3, 61, usize::MAX] {
            let p = temp(&format!("invalid-{invalid}"));
            assert!(write_cnf(invalid, &p).is_err(), "n={invalid} should fail");
            assert!(!p.exists());
        }
        let p = temp("valid-4");
        write_cnf(4, &p).unwrap();
        let text = fs::read_to_string(&p).unwrap();
        let _ = fs::remove_file(&p);
        let lines: Vec<_> = text.lines().collect();
        // n=4: 6 vars, clauses = 4*(C(3,4)+C(3,1)) + 3*C(4,4) = 4*3 + 3 = 15
        assert_eq!(lines[0], "p cnf 6 15");
        assert_eq!(lines.len(), 16);
    }

    #[test]
    fn decode_and_validate_handles_valid_and_malformed_solutions() {
        // Out-of-range vertex counts fail before file I/O.
        let missing = temp("missing-sol");
        for bad_n in [0, 1, 3, 61, usize::MAX] {
            assert!(decode_and_validate(&missing, bad_n).is_err());
        }
        assert!(decode_and_validate(&missing, 10).is_err());

        let write_sol = |tag: &str, body: &str| {
            let p = temp(tag);
            fs::write(&p, body).unwrap();
            p
        };

        // Empty / malformed / out-of-range / conflicting / incomplete models.
        for (tag, n, content) in [
            ("empty", 4, ""),
            ("non-numeric", 4, "v 1 foo 0\n"),
            ("out-of-range", 4, "v 7 0\n"),
            ("i64-min", 4, "v -9223372036854775808 0\n"),
            ("conflicting", 4, "v 1 2 3 4 5 6 -1 0\n"),
            ("incomplete", 4, "v 1 2 3 4 5 0\n"),
            ("non-cubic", 4, "v -1 -2 -3 -4 -5 -6 0\n"),
            // K4 is cubic on 4 vertices, but contains 4-cycles.
            ("k4-c4", 4, "v 1 2 3 4 5 6 0\n"),
        ] {
            let p = write_sol(tag, content);
            assert!(decode_and_validate(&p, n).is_err(), "{tag} should fail");
            let _ = fs::remove_file(&p);
        }

        // Valid Petersen graph on n=10 split across multiple `v` lines with comments.
        let mut petersen_edges = std::collections::HashSet::new();
        for i in 0..5 {
            petersen_edges.insert(var(10, i, (i + 1) % 5));
            petersen_edges.insert(var(10, i, i + 5));
            petersen_edges.insert(var(10, i + 5, ((i + 2) % 5) + 5));
        }
        let mut model = String::from("c solver comment\ns SATISFIABLE\n");
        for chunk in (1..=45usize).collect::<Vec<_>>().chunks(9) {
            model.push('v');
            for &v in chunk {
                if petersen_edges.contains(&v) {
                    model.push_str(&format!(" {v}"));
                } else {
                    model.push_str(&format!(" -{v}"));
                }
            }
            model.push_str(" 0\n");
        }
        let p = write_sol("petersen-valid", &model);
        let graph = decode_and_validate(&p, 10).unwrap();
        let _ = fs::remove_file(&p);
        assert_eq!(graph.len(), 10);
        for (i, row) in graph.iter().enumerate() {
            assert!(!row[i]);
            assert_eq!(row.iter().filter(|&&e| e).count(), 3);
            for (j, &edge) in row.iter().enumerate() {
                assert_eq!(edge, graph[j][i]);
            }
        }
    }

    #[test]
    fn solve_handles_missing_solver_and_unix_exit_codes() {
        let cnf = temp("solve-cnf");
        let sol = temp("solve-out");
        fs::write(&cnf, "p cnf 1 0\n").unwrap();
        let res = solve("/nonexistent-sat-solver-lafto", &cnf, &sol, 1).unwrap();
        assert_eq!(res, None);

        #[cfg(unix)]
        {
            let make_script = |tag: &str, body: &str| {
                let p = temp(tag);
                fs::write(&p, format!("{body}\n")).unwrap();
                p
            };
            let sat = make_script("sat-sh", "echo 's SATISFIABLE'; exit 10");
            let unsat = make_script("unsat-sh", "echo 's UNSATISFIABLE'; exit 20");
            let fail = make_script("fail-sh", "exit 2");
            let slow = make_script("slow-sh", "sleep 5");

            assert_eq!(solve("/bin/sh", &sat, &sol, 5).unwrap(), Some(true));
            assert_eq!(solve("/bin/sh", &unsat, &sol, 5).unwrap(), Some(false));
            assert!(solve("/bin/sh", &fail, &sol, 5).is_err());
            let started = Instant::now();
            assert_eq!(solve("/bin/sh", &slow, &sol, 1).unwrap(), None);
            assert!(started.elapsed() < Duration::from_secs(4));

            for f in [sat, unsat, fail, slow] {
                let _ = fs::remove_file(f);
            }
        }
        let _ = fs::remove_file(&cnf);
        let _ = fs::remove_file(&sol);
    }

    #[test]
    fn randomized_combinations_and_cnf_validation() {
        let mut rng = 0x5EED_6464_1234_ABCDu64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        // Randomized combination count & strict ordering invariants.
        for _ in 0..100 {
            let len = (next() % 11) as usize;
            let k = (next() % (len as u64 + 3)) as usize;
            let values: Vec<usize> = (0..len).map(|i| i * 3 + 1).collect();
            let mut count = 0u64;
            let mut prev: Option<Vec<usize>> = None;
            combinations(&values, k, |c| {
                assert_eq!(c.len(), k);
                for w in c.windows(2) {
                    assert!(w[0] < w[1]);
                }
                if let Some(ref p) = prev {
                    assert!(p.as_slice() < c);
                }
                prev = Some(c.to_vec());
                count += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(count, choose(len, k));
        }

        // Randomized 6-vertex models checked against decode_and_validate.
        for trial in 0..50 {
            let n = 6usize;
            let vars = n * (n - 1) / 2;
            let mut adj = vec![vec![false; n]; n];
            let mut model = String::from("v");
            for i in 0..n {
                let (head, tail) = adj.split_at_mut(i + 1);
                let row_i = &mut head[i];
                for (offset, row_j) in tail.iter_mut().enumerate() {
                    let j = i + 1 + offset;
                    let v = var(n, i, j);
                    let edge = (next() & 1) == 1;
                    row_i[j] = edge;
                    row_j[i] = edge;
                    if edge {
                        model.push_str(&format!(" {v}"));
                    } else {
                        model.push_str(&format!(" -{v}"));
                    }
                }
            }
            model.push_str(" 0\n");
            let p = temp(&format!("rand-{trial}"));
            fs::write(&p, &model).unwrap();
            let is_cubic = adj.iter().all(|row| row.iter().filter(|&&e| e).count() == 3);
            let has_c4 = (0..n).any(|i| {
                (i + 1..n).any(|j| (0..n).filter(|&k| adj[i][k] && adj[j][k]).count() >= 2)
            });
            let res = decode_and_validate(&p, n);
            let _ = fs::remove_file(&p);
            assert_eq!(res.is_ok(), is_cubic && !has_c4 && vars == 15);
        }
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
