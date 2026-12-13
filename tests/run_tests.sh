#!/usr/bin/env bash
# tests/run_tests.sh — regression + gap suite for crusty.
# Usage: tests/run_tests.sh [--bench]
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
CRUSTY=${CRUSTY:-target/release/crusty}
OUT=tests/testout
mkdir -p "$OUT"

pass=0; fail=0; gap=0; gap_fixed=0; negok=0; negfail=0

red()   { printf '\033[31m%s\033[0m' "$1"; }
green() { printf '\033[32m%s\033[0m' "$1"; }
yellow(){ printf '\033[33m%s\033[0m' "$1"; }

echo "== regression tests (crusty must compile, run, match expected) =="
for src in tests/cases/*.c tests/cases/*.cpp; do
    [ -e "$src" ] || continue
    name=$(basename "$src"); name=${name%.*}
    exp="tests/cases/$name.expected"
    exe="$OUT/$name"
    log="$OUT/$name.compile.log"
    if ! "$CRUSTY" "$src" -o "$exe" >"$log" 2>&1; then
        fail=$((fail+1)); printf '  %s %s\n' "$(red FAIL)" "$name (compile)"; sed -n '1,3p' "$log" | sed 's/^/      /'
        continue
    fi
    timeout 10 "$exe" >"$OUT/$name.out" 2>&1
    rc=$?
    if [ $rc -ne 0 ]; then
        fail=$((fail+1)); printf '  %s %s (exit %d)\n' "$(red FAIL)" "$name" "$rc"
        continue
    fi
    if diff -u "$exp" "$OUT/$name.out" >"$OUT/$name.diff" 2>&1; then
        pass=$((pass+1)); printf '  %s %s\n' "$(green PASS)" "$name"
    else
        fail=$((fail+1)); printf '  %s %s (output)\n' "$(red FAIL)" "$name"
        sed -n '3,12p' "$OUT/$name.diff" | sed 's/^/      /'
    fi
done

echo
echo "== reference: gcc/g++ output vs expected (sanity of expectations) =="
refbad=0
for src in tests/cases/*.c tests/cases/*.cpp; do
    [ -e "$src" ] || continue
    name=$(basename "$src"); name=${name%.*}
    exp="tests/cases/$name.expected"
    ref="$OUT/$name.ref"
    case "$src" in
        *.cpp) cc="g++ -std=c++17" ;;
        *)     cc="gcc -std=c11 -w" ;;
    esac
    if ! $cc "$src" -o "$ref" >/dev/null 2>&1; then
        echo "  $(yellow REF-FAIL) $name"; refbad=$((refbad+1)); continue
    fi
    timeout 10 "$ref" >"$OUT/$name.refout" 2>&1
    if ! diff -q "$exp" "$OUT/$name.refout" >/dev/null 2>&1; then
        echo "  $(yellow EXPECTED-MISMATCH) $name"; diff -u "$exp" "$OUT/$name.refout" | sed -n '3,8p' | sed 's/^/      /'
        refbad=$((refbad+1))
    fi
done
[ $refbad -eq 0 ] && echo "  $(green OK) all expected outputs match gcc/g++"

echo
echo "== known gaps (expected to fail or differ) =="
for src in tests/gaps/g*.c; do
    [ -e "$src" ] || continue
    name=$(basename "$src"); name=${name%.*}
    exp="tests/gaps/$name.expected"
    exe="$OUT/$name"
    log="$OUT/$name.compile.log"
    if ! "$CRUSTY" "$src" -o "$exe" >"$log" 2>&1; then
        gap=$((gap+1)); printf '  %s %s (compile rejected)\n' "$(yellow GAP)" "$name"
        continue
    fi
    timeout 5 "$exe" >"$OUT/$name.out" 2>&1
    rc=$?
    if [ $rc -ne 0 ]; then
        gap=$((gap+1)); printf '  %s %s (crash/exit %d)\n' "$(yellow GAP)" "$name" "$rc"
        continue
    fi
    if diff -q "$exp" "$OUT/$name.out" >/dev/null 2>&1; then
        gap_fixed=$((gap_fixed+1)); printf '  %s %s (works now: matches expected)\n' "$(green FIXED)" "$name"
    else
        gap=$((gap+1)); printf '  %s %s (wrong output)\n' "$(yellow GAP)" "$name"
        diff -u "$exp" "$OUT/$name.out" | sed -n '3,8p' | sed 's/^/      /'
    fi
done

echo
echo "== negative tests (must be rejected) =="
for src in tests/neg_*.c; do
    [ -e "$src" ] || continue
    name=$(basename "$src" .c)
    if "$CRUSTY" "$src" -o "$OUT/$name" >"$OUT/$name.log" 2>&1; then
        negfail=$((negfail+1)); printf '  %s %s (accepted, should fail)\n' "$(red FAIL)" "$name"
    else
        negok=$((negok+1)); printf '  %s %s: %s\n' "$(green PASS)" "$name" "$(head -1 "$OUT/$name.log")"
    fi
done

echo
echo "== dependency generation (-M/-MM list headers like gcc) =="
dep_ok=0; dep_bad=0
norm_deps() { sed 's/\\$//' | tr -s ' \n' ' ' | tr ' ' '\n' | grep -v '^$' | sort; }
for mode in -M -MM; do
    gcc "$mode" -Itests/deps tests/deps/main.c | norm_deps > "$OUT/dep_gcc.txt"
    "$CRUSTY" "$mode" -Itests/deps tests/deps/main.c | norm_deps > "$OUT/dep_crusty.txt"
    if diff -q "$OUT/dep_gcc.txt" "$OUT/dep_crusty.txt" >/dev/null 2>&1; then
        dep_ok=$((dep_ok+1)); echo "  $(green OK) $mode"
    else
        dep_bad=$((dep_bad+1)); echo "  $(red FAIL) $mode"
        diff -u "$OUT/dep_gcc.txt" "$OUT/dep_crusty.txt" | sed -n '3,8p' | sed 's/^/      /'
    fi
done

echo
echo "== shared library (-shared, x86-64) =="
sh_ok=0; sh_bad=0
if "$CRUSTY" -shared -fPIC tests/shared/lib.c -o "$OUT/libsharedtest.so" >"$OUT/shared_lib.log" 2>&1 \
   && "$CRUSTY" tests/shared/main.c -L"$OUT" -lsharedtest -o "$OUT/shared_main" >"$OUT/shared_main.log" 2>&1 \
   && LD_LIBRARY_PATH="$OUT" "$OUT/shared_main" >"$OUT/shared.out" 2>&1 \
   && diff -q tests/shared/expected "$OUT/shared.out" >/dev/null 2>&1; then
    sh_ok=$((sh_ok+1)); echo "  $(green OK) dlopen-style link + run"
else
    sh_bad=$((sh_bad+1)); echo "  $(red FAIL) shared library"
    sed -n '1,3p' "$OUT/shared_main.log" | sed 's/^/      /'
fi

echo
echo "== -S/--keep-asm for three targets (assemble with host toolchain) =="
asm_ok=0; asm_bad=0
"$CRUSTY" --target=x86_64 -S --keep-asm tests/cases/t01_arith.c -o "$OUT/asm_x86.s" >/dev/null 2>&1 \
    && gcc -c "$OUT/asm_x86.s" -o "$OUT/asm_x86.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) x86_64"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) x86_64"; }
"$CRUSTY" --target=aarch64 -S --keep-asm tests/cases/t01_arith.c -o "$OUT/asm_a64.s" >/dev/null 2>&1 \
    && clang --target=aarch64-linux-gnu -c "$OUT/asm_a64.s" -o "$OUT/asm_a64.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) aarch64"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) aarch64"; }
"$CRUSTY" --target=arm -S --keep-asm tests/cases/t01_arith.c -o "$OUT/asm_arm.s" >/dev/null 2>&1 \
    && clang --target=arm-linux-gnueabihf -c "$OUT/asm_arm.s" -o "$OUT/asm_arm.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) arm32"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) arm32"; }

echo
echo "== freestanding link (no libc, no gcc; as+ld or clang+lld) =="
fs_ok=0; fs_bad=0
"$CRUSTY" -S tests/freestanding/free.c -o "$OUT/free.s" >/dev/null 2>&1
if as tests/freestanding/start.s -o "$OUT/start.o" >/dev/null 2>&1 \
   && as "$OUT/free.s" -o "$OUT/free.o" >/dev/null 2>&1 \
   && ld "$OUT/start.o" "$OUT/free.o" -o "$OUT/free_ld" >/dev/null 2>&1; then
    "$OUT/free_ld"; rc=$?
else rc=255; fi
if [ "$rc" -eq 16 ]; then fs_ok=$((fs_ok+1)); echo "  $(green OK) as+ld (exit 16)"; else fs_bad=$((fs_bad+1)); echo "  $(red FAIL) as+ld (exit $rc)"; fi
if clang -c tests/freestanding/start.s -o "$OUT/start_c.o" >/dev/null 2>&1 \
   && clang -c "$OUT/free.s" -o "$OUT/free_c.o" >/dev/null 2>&1 \
   && ld.lld "$OUT/start_c.o" "$OUT/free_c.o" -o "$OUT/free_lld" >/dev/null 2>&1; then
    "$OUT/free_lld"; rc=$?
else rc=255; fi
if [ "$rc" -eq 16 ]; then fs_ok=$((fs_ok+1)); echo "  $(green OK) clang+lld (exit 16)"; else fs_bad=$((fs_bad+1)); echo "  $(red FAIL) clang+lld (exit $rc)"; fi

echo
echo "== summary =="
printf '  regression: %s passed, %s failed\n' "$(green $pass)" "$(red $fail)"
printf '  gaps:       %s still missing, %s unexpectedly working\n' "$(yellow $gap)" "$(green $gap_fixed)"
printf '  negative:   %s rejected, %s wrongly accepted\n' "$(green $negok)" "$(red $negfail)"
printf '  deps:       %s ok, %s failed\n' "$(green $dep_ok)" "$(red $dep_bad)"
printf '  shared:     %s ok, %s failed\n' "$(green $sh_ok)" "$(red $sh_bad)"
printf '  assembly:   %s ok, %s failed\n' "$(green $asm_ok)" "$(red $asm_bad)"
printf '  freestanding: %s ok, %s failed\n' "$(green $fs_ok)" "$(red $fs_bad)"

if [ "${1:-}" = "--bench" ]; then
    echo
    echo "== compile-time benchmark (10 runs each, ms) =="
    for src in tests/cases/t01_arith.c tests/cases/t18_sort.c; do
        name=$(basename "$src")
        for cc in "$CRUSTY" "gcc -O0" "gcc -O2" "clang -O0"; do
            t0=$(date +%s%N)
            for i in $(seq 10); do $cc "$src" -o "$OUT/bench" >/dev/null 2>&1; done
            t1=$(date +%s%N)
            echo "  $name | $cc: $(( (t1-t0)/10000000 )) ms/compile"
        done
    done
fi

[ $fail -eq 0 ] && [ $negfail -eq 0 ] && [ $dep_bad -eq 0 ] && [ $sh_bad -eq 0 ] && [ $asm_bad -eq 0 ] && [ $fs_bad -eq 0 ] && exit 0 || exit 1
