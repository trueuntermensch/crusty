#!/usr/bin/env python3
"""Differential fuzz: random integer expressions, crusty vs gcc -O0 -fwrapv."""
import random, subprocess, sys, os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRUSTY = os.path.join(ROOT, "target/release/crusty")
OUT = os.path.join(ROOT, "tmp/testout")
os.makedirs(OUT, exist_ok=True)

OPS = ["+", "-", "*", "&", "|", "^", "<", ">", "<=", ">=", "==", "!=", "&&", "||"]

def expr(rng, vars, depth):
    if depth <= 0 or rng.random() < 0.3:
        return rng.choice(vars + [str(rng.randint(-20, 20))])
    r = rng.random()
    if r < 0.12:
        return f"(-({expr(rng, vars, depth-1)}))"
    if r < 0.2:
        return f"(~({expr(rng, vars, depth-1)}))"
    if r < 0.28:
        return f"(!({expr(rng, vars, depth-1)}))"
    if r < 0.36:
        return f"({expr(rng, vars, depth-1)} ? {expr(rng, vars, depth-1)} : {expr(rng, vars, depth-1)})"
    if r < 0.44:
        return f"({expr(rng, vars, depth-1)} / (({expr(rng, vars, depth-1)}) | 1))"
    if r < 0.5:
        return f"({expr(rng, vars, depth-1)} % (({expr(rng, vars, depth-1)}) | 1))"
    if r < 0.58:
        return f"({expr(rng, vars, depth-1)} << (({expr(rng, vars, depth-1)}) & 7))"
    if r < 0.66:
        return f"({expr(rng, vars, depth-1)} >> (({expr(rng, vars, depth-1)}) & 7))"
    op = rng.choice(OPS)
    return f"({expr(rng, vars, depth-1)} {op} {expr(rng, vars, depth-1)})"

def gen(seed):
    rng = random.Random(seed)
    vars = [f"v{i}" for i in range(6)]
    lines = ["int printf(const char *, ...);", "int main(void) {"]
    for v in vars:
        lines.append(f"    int {v} = {rng.randint(-20, 20)};")
    for _ in range(25):
        v = rng.choice(vars)
        if rng.random() < 0.4:
            lines.append(f"    {v} = {expr(rng, vars, 3)};")
        else:
            lines.append(f'    printf("%d\\n", {expr(rng, vars, 3)});')
    lines += ["    return 0;", "}"]
    return "\n".join(lines) + "\n"

def run(cmd):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
    return p.returncode, p.stdout, p.stderr

fails = 0
n = int(sys.argv[1]) if len(sys.argv) > 1 else 100
for seed in range(n):
    src = os.path.join(OUT, f"fuzz_{seed}.c")
    with open(src, "w") as f:
        f.write(gen(seed))
    exe_crc = os.path.join(OUT, f"fuzz_{seed}_crc")
    exe_gcc = os.path.join(OUT, f"fuzz_{seed}_gcc")
    rc, _, err = run([CRUSTY, src, "-o", exe_crc])
    if rc != 0:
        print(f"seed {seed}: crusty compile failed: {err.strip()[:160]}")
        fails += 1
        continue
    rc, _, err = run(["gcc", "-O0", "-fwrapv", "-w", src, "-o", exe_gcc])
    if rc != 0:
        print(f"seed {seed}: gcc compile failed: {err.strip()[:160]}")
        fails += 1
        continue
    rc1, out1, _ = run([exe_crc])
    rc2, out2, _ = run([exe_gcc])
    if rc1 != rc2 or out1 != out2:
        print(f"seed {seed}: MISMATCH (exit {rc1} vs {rc2})")
        for a, b in zip(out1.splitlines(), out2.splitlines()):
            if a != b:
                print(f"   crusty={a!r} gcc={b!r}")
                break
        fails += 1
print(f"{n - fails}/{n} differential programs matched")
sys.exit(1 if fails else 0)
