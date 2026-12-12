#!/usr/bin/env python3
"""Differential fuzz: random double/int expressions, crusty vs gcc -O0."""
import random, subprocess, sys, os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRUSTY = os.path.join(ROOT, "target/release/crusty")
OUT = os.path.join(ROOT, "tmp/testout")
os.makedirs(OUT, exist_ok=True)

def fexpr(rng, depth):
    if depth <= 0 or rng.random() < 0.3:
        return rng.choice(["a", "b", "c", str(round(rng.uniform(-5, 5), 2))])
    r = rng.random()
    if r < 0.12:
        return f"(-({fexpr(rng, depth-1)}))"
    if r < 0.24:
        return f"((double)(int)({fexpr(rng, depth-1)}))"
    if r < 0.34:
        return f"(({fexpr(rng, depth-1)}) > ({fexpr(rng, depth-1)}) ? ({fexpr(rng, depth-1)}) : ({fexpr(rng, depth-1)}))"
    if r < 0.5:
        return f"(({fexpr(rng, depth-1)}) / (({fexpr(rng, depth-1)}) * ({fexpr(rng, depth-1)}) + 1.0))"
    op = rng.choice(["+", "-", "*"])
    return f"(({fexpr(rng, depth-1)}) {op} ({fexpr(rng, depth-1)}))"

def gen(seed):
    rng = random.Random(seed)
    lines = ["int printf(const char *, ...);", "int main(void) {"]
    for v in "abc":
        lines.append(f"    double {v} = {round(rng.uniform(-5, 5), 2)};")
    for _ in range(20):
        lines.append(f'    printf("%.6f\\n", {fexpr(rng, 3)});')
    lines += ["    return 0;", "}"]
    return "\n".join(lines) + "\n"

def run(cmd):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
    return p.returncode, p.stdout, p.stderr

fails = 0
n = int(sys.argv[1]) if len(sys.argv) > 1 else 50
for seed in range(n):
    src = os.path.join(OUT, f"ffuzz_{seed}.c")
    with open(src, "w") as f:
        f.write(gen(seed))
    a = os.path.join(OUT, f"ffuzz_{seed}_crc")
    b = os.path.join(OUT, f"ffuzz_{seed}_gcc")
    rc, _, err = run([CRUSTY, src, "-o", a])
    if rc != 0:
        print(f"seed {seed}: crusty compile failed: {err.strip()[:160]}"); fails += 1; continue
    rc, _, err = run(["gcc", "-O0", "-w", src, "-o", b])
    if rc != 0:
        print(f"seed {seed}: gcc compile failed: {err.strip()[:160]}"); fails += 1; continue
    rc1, o1, _ = run([a]); rc2, o2, _ = run([b])
    if rc1 != rc2 or o1 != o2:
        print(f"seed {seed}: MISMATCH")
        for x, y in zip(o1.splitlines(), o2.splitlines()):
            if x != y:
                print(f"   crusty={x!r} gcc={y!r}"); break
        fails += 1
print(f"{n - fails}/{n} float programs matched")
sys.exit(1 if fails else 0)
