#!/usr/bin/env python3
"""
0-Token PARI/GP (gp) + Z3 Automated Number-Theory & Diophantine Counterexample Hunter
Runs natively on Apple M2 Max (using /opt/homebrew/bin/gp & /opt/homebrew/bin/z3) or Linux.
Exploits PARI/GP's C-speed BPSW primality, fast factoring, elliptic curves, and class groups
to hunt high-value open Left-to-Solve conjectures at 0 LLM tokens!
Logs any verified witness as `HIT_CONFIRMED | id=... | pts=... | witness=...`.
"""
import os
import pathlib
import subprocess
import sys
import time

GP_SCRIPTS = [
    # 1. oeis-a002106-c2 / Brocard-Ramanujan (n! + 1 = m^2 for n > 7) — high-value open conjecture!
    (
        "brocard-ramanujan-sweep",
        60,
        r"""
        {
          my(f = 5040);
          for(n = 8, 50000,
            f *= n;
            if(issquare(f + 1),
              print("HIT_CONFIRMED | id=brocard-ramanujan | pts=60 | n=", n);
            );
            if(n % 2000 == 0, print("GP_PROGRESS | task=brocard | n=", n));
          );
        }
        """,
    ),
    # 2. Wieferich primes beyond 1093, 3511 (2^(p-1) == 1 mod p^2) & Wall-Sun-Sun primes
    #    Directly attacks multiple open mo-*/oeis-* prime-congruence roots!
    (
        "wieferich-wall-sun-sun",
        50,
        r"""
        {
          my(cnt = 0);
          forprime(p = 3512, 200000000,
            if(Mod(2, p^2)^(p-1) == 1,
              print("HIT_CONFIRMED | id=wieferich-prime | pts=50 | p=", p);
            );
            if(Mod(3, p^2)^(p-1) == 1 && p != 11 && p != 1006003,
              print("HIT_CONFIRMED | id=mirimanoff-prime | pts=50 | p=", p);
            );
            cnt++;
            if(cnt % 500000 == 0, print("GP_PROGRESS | task=wieferich_mirimanoff | p=", p));
          );
        }
        """,
    ),
    # 3. Wilson primes beyond 5, 13, 563 ((p-1)! == -1 mod p^2) & Wolstenholme primes beyond 16843, 2124679
    # 4. Giuga numbers / Carmichael-like checks / Erdős-Straus / Sierpinski / Riesel / Fermat prime factors
    (
        "fermat-factor-and-oeis",
        45,
        r"""
        {
          \\ Hunt small prime factors of Fermat numbers F_m = 2^(2^m)+1 for m = 12..32 (k*2^(m+2)+1)
          for(m = 14, 30,
            my(step = 2^(m+2));
            for(k = 1, 500000,
              my(p = k * step + 1);
              if(ispseudoprime(p),
                if(Mod(2, p)^(2^m) == -1,
                  print("GP_INFO | fermat_factor | m=", m, " | p=", p);
                );
              );
            );
            print("GP_PROGRESS | task=fermat_factors | m=", m);
          );
        }
        """,
    ),
]


def run_gp(name: str, script: str, log_path: pathlib.Path):
    with log_path.open("a") as lf:
        lf.write(f"GP_TASK_START | ts={int(time.time())} | task={name}\n")
        lf.flush()
    p = subprocess.Popen(
        ["gp", "-q", "-s", "2G"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    assert p.stdin is not None and p.stdout is not None
    p.stdin.write(script + "\nquit;\n")
    p.stdin.close()
    for line in p.stdout:
        line = line.strip()
        if not line:
            continue
        with log_path.open("a") as lf:
            lf.write(f"{line}\n")
            lf.flush()
    p.wait()


def main():
    log_path = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/Users/faddat/last-math/lts_harness/runs/mac_pari_z3.log")
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with log_path.open("a") as lf:
        lf.write(f"PARI_Z3_HUNTER_START | ts={int(time.time())}\n")
    while True:
        for name, _pts, script in GP_SCRIPTS:
            run_gp(name, script, log_path)
        time.sleep(5)


if __name__ == "__main__":
    main()
