#!/usr/bin/env python3
"""Differential fuzzer: generates random valid C programs with structs, pointers,
arrays, loops, switches, bitops, ternary ops, and floats, and compares crusty
(-O0 and -O2) output against gcc."""
import os
import random
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRUSTY = os.path.join(ROOT, "target", "release", "crusty")
OUT = os.path.join(ROOT, "tests", "testout", "fuzz_diff")


def gen_program(seed: int) -> str:
    rng = random.Random(seed)
    lines = [
        "#include <stdio.h>",
        "#include <stdint.h>",
        "struct Pair { int a; short b; char c; double d; };",
        "static struct Pair make_pair(int x) {",
        "    struct Pair p = { x, (short)(x * 3), (char)(x & 0x3f), (double)x * 0.25 };",
        "    return p;",
        "}",
        "int main(void) {",
        "    int arr[6] = {1, 2, 3, 4, 5, 6};",
        "    int *p = arr;",
        "    int acc = 0;",
        "    double dacc = 0.5;",
    ]
    n_vars = 4
    for i in range(n_vars):
        lines.append(f"    long long v{i} = {rng.randint(-50, 50)};")
    for step in range(12):
        kind = rng.choice(["arith", "loop", "switch", "struct", "ptr", "cond"])
        v = f"v{rng.randrange(n_vars)}"
        if kind == "arith":
            op = rng.choice(["+", "-", "*", "&", "|", "^"])
            rhs = rng.choice([f"v{rng.randrange(n_vars)}", str(rng.randint(1, 17))])
            lines.append(f"    {v} = ({v} {op} {rhs}) & 0xfffff;")
        elif kind == "loop":
            n = rng.randint(1, 5)
            lines.append(f"    for (int i{step} = 0; i{step} < {n}; i{step}++) {{ acc += arr[i{step}] + {rng.randint(0, 7)}; }}")
        elif kind == "switch":
            lines.append(f"    switch (({v}) & 3) {{")
            lines.append(f"        case 0: acc += 11; break;")
            lines.append(f"        case 1: acc += 23;")
            lines.append(f"        case 2: acc += 37; break;")
            lines.append(f"        default: acc += 53; break;")
            lines.append("    }")
        elif kind == "struct":
            lines.append(f"    struct Pair pr{step} = make_pair((int)({v} & 31));")
            lines.append(f"    acc += pr{step}.a + pr{step}.b + pr{step}.c; dacc += pr{step}.d;")
        elif kind == "ptr":
            idx = rng.randint(0, 4)
            lines.append(f"    acc += *(p + {idx});")
        elif kind == "cond":
            lines.append(f"    acc += ({v} > 0) ? 7 : -3;")
    lines.append('    printf("%d %lld %lld %.2f\\n", acc, v0, v1, dacc);')
    lines.append("    return 0;")
    lines.append("}")
    return "\n".join(lines) + "\n"


def run_cmd(cmd):
    return subprocess.run(cmd, capture_output=True, text=True, timeout=15)


def main() -> int:
    os.makedirs(OUT, exist_ok=True)
    count = int(sys.argv[1]) if len(sys.argv) > 1 else 40
    for i in range(count):
        src = os.path.join(OUT, f"fuzz_{i}.c")
        with open(src, "w") as f:
            f.write(gen_program(1000 + i))
        gcc_bin = os.path.join(OUT, f"gcc_{i}")
        r_gcc = run_cmd(["gcc", "-O2", "-w", src, "-o", gcc_bin])
        if r_gcc.returncode != 0:
            print(f"gcc failed on {i}: {r_gcc.stderr}")
            return 1
        out_gcc = run_cmd([gcc_bin]).stdout
        for opt in ("-O0", "-O2"):
            cr_bin = os.path.join(OUT, f"cr_{opt}_{i}")
            r_cr = run_cmd([CRUSTY, opt, src, "-o", cr_bin])
            if r_cr.returncode != 0:
                print(f"crusty {opt} compile failed on {i}: {r_cr.stderr}")
                return 1
            out_cr = run_cmd([cr_bin]).stdout
            if out_cr != out_gcc:
                print(f"MISMATCH on {i} ({opt}):\n  gcc:    {out_gcc!r}\n  crusty: {out_cr!r}")
                return 1
        for p in (src, gcc_bin, os.path.join(OUT, f"cr_-O0_{i}"), os.path.join(OUT, f"cr_-O2_{i}")):
            if os.path.exists(p):
                os.remove(p)
    print(f"fuzz_diff: {count} programs x (-O0, -O2) matched gcc")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
