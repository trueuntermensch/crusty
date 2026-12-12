#!/bin/sh
# Compact compile+execute test: compare crusty vs gcc vs clang.
set -e
mkdir -p "$PWD/tmp"
T=$(mktemp -d "$PWD/tmp/XXXXXX"); trap 'rm -rf "$T"' EXIT
CRUSTY=${CRUSTY:-/home/darling/crusty/target/release/crusty}

cat > "$T/t.c" <<'EOF'
int printf(const char *, ...);
int main(void) {
    long s = 0;
    for (long i = 0; i < 100000000; i++) s += i ^ (i >> 3);
    printf("s=%ld\n", s);
    return 0;
}
EOF

ref=""
run() {  # label outfile compiler...
    label=$1; out=$2; shift 2
    t0=$(date +%s%N); "$@" -o "$out" "$T/t.c" 2>/dev/null; t1=$(date +%s%N)
    c=$(( (t1 - t0) / 1000000 ))
    t0=$(date +%s%N); r=$("$out"); t1=$(date +%s%N)
    e=$(( (t1 - t0) / 1000000 ))
    case $r in s=*) ;; *) echo "$label: WRONG OUTPUT ($r)"; exit 1;; esac
    if [ -n "$ref" ] && [ "$r" != "$ref" ]; then echo "$label: MISMATCH ($r != $ref)"; exit 1; fi
    [ -z "$ref" ] && ref=$r
    printf '%-10s %8dms %8dms\n' "$label" "$c" "$e"
}

printf '%-10s %9s %9s\n' tool compile execute
run crusty       "$T/crusty"   "$CRUSTY"
run 'gcc -O0' "$T/gcc0"  gcc -O0
run 'gcc -O2' "$T/gcc2"  gcc -O2
run clang     "$T/clang" clang
