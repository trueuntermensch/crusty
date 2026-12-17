#!/usr/bin/env bash
# tests/run_tests.sh — regression suite for crusty.
# Usage: tests/run_tests.sh [--bench]
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
CRUSTY=${CRUSTY:-target/release/crusty}
OUT=tests/testout
mkdir -p "$OUT"

pass=0; fail=0; negok=0; negfail=0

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
    # Convention: *_lm.c links libm, *_pthread.c links pthread.
    extra=""
    case "$src" in *_lm.c) extra="-lm" ;; *_pthread.c) extra="-pthread" ;; esac
    if ! "$CRUSTY" "$src" -o "$exe" $extra >"$log" 2>&1; then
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
    if [ "$name" = "t19_cpp" ]; then
        echo "  $(yellow REF-SKIP) $name (crusty-specific C++ syntax layer; no gcc/g++ equivalent)"; continue
    fi
    case "$name" in
        *c23*|*embed*|*bitint*|t82_*|t83_*) cc="gcc -std=c23 -w" ;;
        *gnu*) cc="gcc -std=gnu11 -w" ;;
        t14_decls) cc="gcc -std=gnu89 -w" ;;
        *) case "$src" in *.cpp) cc="g++ -std=c++17" ;; *) cc="gcc -std=c11 -w" ;; esac ;;
    esac
    extra=""
    case "$src" in *_lm.c) extra="-lm" ;; *_pthread.c) extra="-pthread" ;; esac
    if ! $cc "$src" -o "$ref" $extra >/dev/null 2>&1; then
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
echo "== negative tests (must be rejected) =="
for src in tests/neg_*.c; do
    [ -e "$src" ] || continue
    name=$(basename "$src" .c)
    if "$CRUSTY" "$src" -o "$OUT/$name" >"$OUT/$name.log" 2>&1; then
        negfail=$((negfail+1)); printf '  %s %s (accepted, should fail)\n' "$(red FAIL)" "$name"
    elif grep -q "panicked" "$OUT/$name.log"; then
        # Unsupported constructs must be clean errors, never panics.
        negfail=$((negfail+1)); printf '  %s %s (panicked, should be a clean error)\n' "$(red FAIL)" "$name"
    else
        negok=$((negok+1)); printf '  %s %s: %s\n' "$(green PASS)" "$name" "$(head -1 "$OUT/$name.log")"
    fi
done

echo
echo "== dependency generation (-M/-MM list headers like gcc) =="
dep_ok=0; dep_bad=0
norm_deps() { sed 's/\\$//; s|/usr/lib/gcc/[^/][^/]*/[^/][^/]*/include|/usr/lib/gcc/include|g' | tr -s ' \n' ' ' | tr ' ' '\n' | grep -v '^$' | sort; }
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
"$CRUSTY" --target=loongarch64 -S --keep-asm tests/cases/t01_arith.c -o "$OUT/asm_la64.s" >/dev/null 2>&1 \
    && clang --target=loongarch64-linux-gnu -c "$OUT/asm_la64.s" -o "$OUT/asm_la64_clang.o" >/dev/null 2>&1 \
    && "$CRUSTY" --target=loongarch64 -c tests/cases/t01_arith.c -o "$OUT/asm_la64.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) loongarch64"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) loongarch64"; }
"$CRUSTY" --target=aarch64 -S --keep-asm tests/neon_ext.c -o "$OUT/asm_a64_neon.s" >/dev/null 2>&1 \
    && clang --target=aarch64-linux-gnu -c "$OUT/asm_a64_neon.s" -o "$OUT/asm_a64_neon.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) aarch64 neon"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) aarch64 neon"; }
"$CRUSTY" --target=arm -S --keep-asm tests/neon_ext.c -o "$OUT/asm_arm_neon.s" >/dev/null 2>&1 \
    && clang --target=arm-linux-gnueabihf -c "$OUT/asm_arm_neon.s" -o "$OUT/asm_arm_neon.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) arm32 neon"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) arm32 neon"; }
"$CRUSTY" --target=riscv64 -S --keep-asm tests/rvv_ext.c -o "$OUT/asm_rvv.s" >/dev/null 2>&1 \
    && clang --target=riscv64-linux-gnu -c "$OUT/asm_rvv.s" -o "$OUT/asm_rvv.o" >/dev/null 2>&1 \
    && { asm_ok=$((asm_ok+1)); echo "  $(green OK) riscv64 rvv"; } || { asm_bad=$((asm_bad+1)); echo "  $(red FAIL) riscv64 rvv"; }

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
if "$CRUSTY" tests/freestanding/free.c "$OUT/start.o" -nostdlib -o "$OUT/free_int" >/dev/null 2>&1; then
    "$OUT/free_int"; rc=$?
else rc=255; fi
if [ "$rc" -eq 16 ]; then fs_ok=$((fs_ok+1)); echo "  $(green OK) crusty internal link (exit 16)"; else fs_bad=$((fs_bad+1)); echo "  $(red FAIL) crusty internal link (exit $rc)"; fi

echo
echo
echo
echo "== mixed ABI (crusty <-> gcc objects) =="
mixedfail=0
gcc -c tests/mixed/helper.c -o "$OUT/helper_gcc.o" >/dev/null 2>&1
"$CRUSTY" -c tests/mixed/helper.c -o "$OUT/helper_crusty.o" >"$OUT/mixed.log" 2>&1
"$CRUSTY" tests/mixed/main.c "$OUT/helper_gcc.o" -o "$OUT/mixed1" >>"$OUT/mixed.log" 2>&1 && timeout 5 "$OUT/mixed1" >"$OUT/mixed1.out" 2>&1 || mixedfail=1
gcc -w tests/mixed/main.c "$OUT/helper_crusty.o" -o "$OUT/mixed2" >>"$OUT/mixed.log" 2>&1 && timeout 5 "$OUT/mixed2" >"$OUT/mixed2.out" 2>&1 || mixedfail=1
printf '3.750000 7.000000\n' > "$OUT/mixed.expected"
if [ $mixedfail -eq 0 ] && diff -q "$OUT/mixed.expected" "$OUT/mixed1.out" >/dev/null && diff -q "$OUT/mixed.expected" "$OUT/mixed2.out" >/dev/null; then
    printf '  %s crusty<->gcc struct/float ABI both directions\n' "$(green PASS)"
else
    mixedfail=1; printf '  %s mixed ABI mismatch\n' "$(red FAIL)"; sed -n '1,5p' "$OUT/mixed.log" | sed 's/^/      /'
fi

echo "== std modes (-std selection) =="
std_bad=0
ver_of() { # $1 = mode flag (may be empty)
    if "$CRUSTY" $1 tests/stdver.c -o "$OUT/stdver_bin" >"$OUT/stdver.log" 2>&1; then
        timeout 5 "$OUT/stdver_bin" 2>/dev/null
    else
        echo "COMPILE_FAIL"
    fi
}
expect_ver() { # $1 = mode flag, $2 = expected __STDC_VERSION__
    got=$(ver_of "$1")
    if [ "$got" = "$2" ]; then printf '  %s %s -> %s\n' "$(green PASS)" "${1:-default}" "$2";
    else std_bad=$((std_bad+1)); printf '  %s %s want %s got %s\n' "$(red FAIL)" "${1:-default}" "$2" "$got"; fi
}
expect_ver "" 202311
expect_ver "-std=c99" 199901
expect_ver "-std=c11" 201112
expect_ver "-std=c17" 201710
expect_ver "-std=c23" 202311
expect_ver "-std=gnu11" 201112
if "$CRUSTY" -std=c99 tests/std_typeof.c -o "$OUT/std_typeof_bin" >/dev/null 2>&1; then
    std_bad=$((std_bad+1)); printf '  %s typeof accepted under -std=c99 (must reject)\n' "$(red FAIL)"
else
    printf '  %s typeof rejected under -std=c99\n' "$(green PASS)"
fi
for mode in "-std=c23" "-std=gnu11" ""; do
    if "$CRUSTY" $mode tests/std_typeof.c -o "$OUT/std_typeof_bin" >/dev/null 2>&1 && timeout 5 "$OUT/std_typeof_bin"; then
        printf '  %s typeof accepted under %s\n' "$(green PASS)" "${mode:-default}"
    else
        std_bad=$((std_bad+1)); printf '  %s typeof rejected under %s (must accept)\n' "$(red FAIL)" "${mode:-default}"
    fi
done
if "$CRUSTY" -std=banana tests/stdver.c -o "$OUT/stdver_bin" >/dev/null 2>&1; then
    std_bad=$((std_bad+1)); printf '  %s -std=banana accepted (must reject)\n' "$(red FAIL)"
else
    printf '  %s -std=banana rejected\n' "$(green PASS)"
fi

echo
echo "== optimisation levels (-O0/-O2 smoke) =="
opt_ok=0; opt_bad=0
for lvl in O0 O2; do
    for name in t01_arith t06_float t15_bitops; do
        exe="$OUT/$name.$lvl"
        if ! "$CRUSTY" -$lvl "tests/cases/$name.c" -o "$exe" >"$OUT/$name.$lvl.log" 2>&1; then
            opt_bad=$((opt_bad+1)); printf '  %s %s %s (compile)\n' "$(red FAIL)" "$lvl" "$name"; continue
        fi
        timeout 10 "$exe" >"$OUT/$name.$lvl.out" 2>&1
        if [ $? -ne 0 ] || ! diff -q "tests/cases/$name.expected" "$OUT/$name.$lvl.out" >/dev/null 2>&1; then
            opt_bad=$((opt_bad+1)); printf '  %s %s %s (output)\n' "$(red FAIL)" "$lvl" "$name"
        else
            opt_ok=$((opt_ok+1)); printf '  %s %s %s\n' "$(green PASS)" "$lvl" "$name"
        fi
    done
done

echo "== summary =="
printf '  regression: %s passed, %s failed\n' "$(green $pass)" "$(red $fail)"
printf '  negative:   %s rejected, %s wrongly accepted\n' "$(green $negok)" "$(red $negfail)"
printf '  deps:       %s ok, %s failed\n' "$(green $dep_ok)" "$(red $dep_bad)"
printf '  shared:     %s ok, %s failed\n' "$(green $sh_ok)" "$(red $sh_bad)"
printf '  mixed ABI:  %s\n' "$([ $mixedfail -eq 0 ] && echo ok || echo FAIL)"
printf '  std modes:  %s\n' "$([ $std_bad -eq 0 ] && echo ok || echo FAIL)"
printf '  assembly:   %s ok, %s failed\n' "$(green $asm_ok)" "$(red $asm_bad)"
printf '  freestanding: %s ok, %s failed\n' "$(green $fs_ok)" "$(red $fs_bad)"
printf '  opt levels:   %s ok, %s failed\n' "$(green $opt_ok)" "$(red $opt_bad)"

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

[ $fail -eq 0 ] && [ $negfail -eq 0 ] && [ $dep_bad -eq 0 ] && [ $sh_bad -eq 0 ] && [ $asm_bad -eq 0 ] && [ $fs_bad -eq 0 ] && [ $std_bad -eq 0 ] && [ $mixedfail -eq 0 ] && [ $opt_bad -eq 0 ] && exit 0 || exit 1
