#!/bin/sh
# Binary speed benchmark: compile + execute the bench programs with
# crusty vs gcc/clang and compare. Execution times are best-of-N;
# compile times are best-of-3. Outputs must match across compilers.
# Usage: sh bench.sh [runs]
set -u
ROOT=$(cd "$(dirname "$0")" && pwd)
cd "$ROOT"
CRUSTY=${CRUSTY:-$ROOT/target/release/crusty}
RUNS=${1:-${BENCH_RUNS:-7}}
[ -x "$CRUSTY" ] || { echo "crusty binary not found at $CRUSTY (build with: cargo build --release)" >&2; exit 1; }
command -v gcc >/dev/null || { echo "gcc required" >&2; exit 1; }
command -v clang >/dev/null || { echo "clang required" >&2; exit 1; }

T=$(mktemp -d "${TMPDIR:-/tmp}/crusty-bench-XXXXXX"); trap 'rm -rf "$T"' EXIT

cat > "$T/intloop.c" <<'EOF'
int printf(const char *, ...);
int main(void) {
    long s = 0;
    for (long i = 0; i < 100000000; i++) s += i ^ (i >> 3);
    printf("s=%ld\n", s);
    return 0;
}
EOF

best_ms() { # n cmd...
    n=$1; shift
    best=999999999
    i=0
    while [ $i -lt "$n" ]; do
        t0=$(date +%s%N); "$@" >/dev/null 2>&1; t1=$(date +%s%N)
        d=$(( (t1 - t0) / 1000000 ))
        [ "$d" -lt "$best" ] && best=$d
        i=$((i + 1))
    done
    echo "$best"
}

# compile <label> <out> <src> -- <compiler...>
compile_bench() {
    label=$1; out=$2; src=$3; shift 3; [ "$1" = "--" ] && shift
    c=$(best_ms 3 "$@" "$src" -o "$out")
    printf '%s' "$c"
}

TOOLS="crusty gcc-O0 gcc-O2 clang-O0 clang-O2"
tool_cmd() {
    case $1 in
        crusty)   echo "$CRUSTY" ;;
        gcc-O0)   echo "gcc -O0" ;;
        gcc-O2)   echo "gcc -O2" ;;
        clang-O0) echo "clang -O0" ;;
        clang-O2) echo "clang -O2" ;;
    esac
}

echo "== machine =="
grep -m1 'model name' /proc/cpuinfo 2>/dev/null | sed 's/model name[^:]*: *//'
gcc --version | head -1
clang --version | head -1
"$CRUSTY" --version 2>/dev/null | head -1 || true

fail=0
run_bench() { # name src
    name=$1; src=$2
    echo
    echo "== $name ($src) =="
    printf '%-10s %10s %10s\n' tool compile execute
    ref=""
    for tool in $TOOLS; do
        out="$T/$name.$tool"
        # shellcheck disable=SC2046
        c=$(compile_bench "$tool" "$out" "$src" -- $(tool_cmd "$tool"))
        if [ ! -x "$out" ]; then echo "$tool: COMPILE FAILED"; fail=1; continue; fi
        got=$("$out" 2>/dev/null)
        if [ -z "$ref" ]; then ref=$got; fi
        if [ "$got" != "$ref" ]; then echo "$tool: OUTPUT MISMATCH"; fail=1; continue; fi
        e=$(best_ms "$RUNS" "$out")
        printf '%-10s %8dms %8dms\n' "$tool" "$c" "$e"
    done
}

run_bench fib tests/bench_fib.c
run_bench intloop "$T/intloop.c"
run_bench fp tests/bench_fp.c

echo
echo "== compile-only: bench_big.c (300 functions, -S) =="
for tool in $TOOLS; do
    # shellcheck disable=SC2046
    c=$(best_ms 3 $(tool_cmd "$tool") -S tests/bench_big.c -o "$T/bb.$tool.s")
    printf '%-10s %8dms\n' "$tool" "$c"
done

if [ $fail -ne 0 ]; then echo "BENCH FAILED (output mismatch)"; exit 1; fi
echo "ok"
