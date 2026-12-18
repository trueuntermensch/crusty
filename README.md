> **Languages:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

<div align="center">
  <img src="cool-logo.webp" alt="crusty logo" width="240" />
  <h1>crusty — a small C compiler in Rust</h1>
</div>

`crusty` is a compact C compiler written in Rust (~25k lines including
six backends), with a full token-stream preprocessor. It emits GNU
assembly for **x86-64**, **AArch64**, **ARM32**, **i386**, **RISC-V64** and **LoongArch64**, assembles
its own output with a built-in assembler (ELF objects written directly), links
freestanding programs with a built-in linker, and delegates hosted linking to
the system toolchain, which keeps the compiler small and portable across
Linux/BSD.

## why?
i hate GNU. old legacy code that barely works on your machine is always worse than something new and fast. 
imo gcc/clang are way too big and bloated.
the less code we have, the fewer vulnerabilities we have, and the faster we compile. 
memory safety, code readability, etc. matter too.
i'll try to reach gcc's performance with a smaller codebase, but i'm still far from daily-driver quality.

## Performance snapshot

Intel i5-13400F, `gcc 16.2.1`, `clang 23.1.7`, `crusty 0.10.14` (default `-O2`). Reproduce with `sh bench.sh`.

| Benchmark | `crusty` (compile / execute) | `gcc -O0` | `gcc -O2` | `clang -O0` | `clang -O2` |
|---|---:|---:|---:|---:|---:|
| **`fib`** (`tests/bench_fib.c`) | **12 ms** / **5 ms** | 19 ms / 14 ms | 44 ms / 3 ms | 29 ms / 22 ms | 33 ms / 8 ms |
| **`intloop`** | 27 ms / **21 ms** | 19 ms / 149 ms | 24 ms / 38 ms | 29 ms / 49 ms | 35 ms / 19 ms |
| **`fp`** (`tests/bench_fp.c`) | **12 ms** / **10 ms** | 21 ms / 39 ms | 23 ms / 10 ms | 42 ms / 38 ms | 33 ms / 20 ms |
| **`bench_big.c`** (300 funcs, `-S`) | **19 ms** | 104 ms | 650 ms | 33 ms | 419 ms |

Highlights: **34.2× faster compile** than `gcc -O2` (`19 ms` vs `650 ms` on `bench_big.c`), **1.8× faster** than `gcc -O2` on `intloop`, **2× faster** than `clang -O2` on `fp`, and **faster than `clang -O2` on `fib`** (`5 ms` vs `8 ms`).

## Build

```sh
cargo build --release
# binary: target/release/crusty
```

## Usage

```sh
crusty hello.c                     # -> hello.out (x86-64 by default)
crusty hello.c -o hello            # explicit output
crusty hello.c -S                  # emit assembly only (hello.out.s)
crusty hello.c --keep-asm          # keep the .s next to the executable
crusty hello.c --parse-only        # front end only (syntax check)
crusty hello.c --linker=clang      # choose the assembler/linker driver
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm | i386 | riscv64 | loongarch64
```

Cross-compilation uses the target's usual driver (`aarch64-linux-gnu-gcc`,
`arm-linux-gnueabihf-gcc`, `riscv64-linux-gnu-gcc`, `loongarch64-linux-gnu-gcc`; i386 uses `gcc -m32`) or any
`--linker` that understands the emitted assembly. `--target=arm` follows
AAPCS32 with 32-bit `long`; i386 is ILP32 with the stack-argument, x87-FP
cdecl ABI; RISC-V64 and LoongArch64 follow LP64D.

Driver flag policy: `-O*`/`-g*`/`-W*`/`-f*` (except `-fPIC`/`-fpic`),
`-m*` (except `-m32`, which is rejected) and `-std=*` are accepted for
Makefile compatibility but ignored, with a one-time warning; unknown
`-std` values, unknown `-O` levels and `-x` languages other than `c`
are errors. `-include FILE` is honoured (processed before the source);
`-imacros` is rejected. User-supplied `.o`/`.a`/`.so` inputs are never
deleted. Parse errors carry `file:line:column` locations.

## Architecture

| Stage | File | Notes |
|-------|------|-------|
| Preprocessor | `src/cpp.rs` | token-stream macros, conditionals, includes |
| Lexer | `src/lexer.rs` | tokenizer, string escapes/concatenation, literals |
| Parser | `src/parser.rs` | recursive descent, symbol table, struct layout |
| AST | `src/ast.rs` | types, expressions, statements, sizes/alignment |
| Codegen | `src/codegen.rs` | target-independent AST walk over a stack machine |
| Backends | `src/backend/{x86_64,aarch64,arm,i386,riscv64,loongarch64}.rs` | instruction selection, ABI, peepholes |
| Assembler | `src/asm.rs`, `src/asm/*.rs`, `src/elf.rs` | built-in assembler for crusty's own emitted subset; ELF object writer |
| Linker | `src/link.rs` | built-in static linker for freestanding (`-nostdlib`) programs; archives pulled on demand |
| Driver | `src/main.rs` | CLI, invokes the assembler/linker |

Value model: expression results live in the accumulator (`%rax`/`eax`, `x0`,
`r0:r1`, or `a0`). Binary operators evaluate the left operand, push it, evaluate
the right, and pop the left into the second register, so `acc = right`,
`second = left` and no operand swap is needed. Floating point uses the same
convention (`xmm0`/`xmm1`, `fa0`/`fa1`, x87 stack). Spilled locals live in stack slots; the
x86-64 backend adds a small register allocator (up to four callee-saved
`r12`–`r15` for integer scalars in functions containing loops, excluding
floating-point and address-taken variables) plus a peephole pass
(compare+branch fusion, `push`/`pop` folding, `incq` for statements,
shift/multiply strength reduction, `x += e` register forms) to keep the
generated code close to `gcc -O0`.

## Supported subset

- `int`, `long`, `char`, `short`, `unsigned`, `float`, `double`, `void`, `enum`
- pointers, multi-dimensional arrays, structs/unions with natural alignment
  and padding, field access via `.`/`->`, typedefs, function pointers
- globals and locals with scalar, aggregate (`{...}`), designated
  (`.x=`, `[i]=`), and string initializers, `char a[] = "s"`, prototypes,
  function definitions, variadic calls (all targets) and definitions
  (`va_start`/`va_arg`/`va_end`/`va_copy` on x86-64/i386; see Limitations), `static` locals
- function-pointer arrays and abstract declarators (`void (**)(void)` in
  casts), GNU attributes between the type and the declarator
- GNU builtins: `__builtin_offsetof`, `__builtin_expect`,
  `__builtin_constant_p`, `__builtin_unreachable`,
  `__builtin_types_compatible_p`, `__builtin_assume_aligned`
- `__FILE__`, `__LINE__`, `__DATE__`, `__TIME__`
- `if`/`else`, `while`, `do`/`while`, `for`, `switch`/`case`/`default`
  (including fallthrough), `break`, `continue`, `return`
- ternary `?:`, comma, casts (including pointer casts), `sizeof`, `_Alignof`
- arithmetic, bitwise, logical, comparison, assignment and compound assignment
- integer and floating-point arithmetic, mixed int/double promotion
- struct arguments and returns of any size: SysV eightbyte classification
  (integer/SSE registers for <=16 bytes, whole aggregate moved to the stack
  when its lanes do not all fit; memory beyond 16; sret for >8-byte returns)
- bitfields, `goto`, `_Alignas(N)`, `static` locals, VLA `int a[n]` (`alloca`)
- calling libc directly (declare it yourself, e.g. `int printf(const char*, ...);`)
- `-shared`/`-fPIC` on x86-64 (GOT-based global addressing; rejected on
  ARM32/i386/RISC-V64); `-M`/`-MM`
  dependency output lists every included header, `-MD`/`-MMD` write it to the
  `.d` file, `-MF`/`-MT` are honored

C11/C23 additions: `_Bool`/`bool` (with 0/1 normalization), `_Static_assert`
(verified, including inside struct/union member lists), `_Noreturn`,
`_Thread_local`/`thread_local` (C23)/`__thread`, `_Alignof`/`alignof`
(rejects incomplete types), `_Alignas`/`alignas`, `_Generic` (atomic
stripped from the controlling expression), `_Atomic` (scalar operations,
`atomic_flag` test-and-set/clear, thread/signal fences, lock-free queries),
`auto` (C23 deduction), `constexpr` (constant-initialized, read-only),
`typeof`/`typeof_unqual`, `nullptr` (`void*`-typed), `true`/`false`,
`static_assert`, `[[...]]` (including validated `[[fallthrough]]`
placement), `__attribute__`, `_Decimal32/64/128` (BID arithmetic via
libgcc helpers, `df`/`dd`/`dl` literals correctly rounded at compile
time), `char16_t`/`char32_t` types and `u`/`U`/`u8`/`L` character and
string literals, floating literals with `f`/`l` suffixes typed `float`/
`long double` (80-bit literals correctly rounded, hex floats too).
C17 needs nothing extra.

### Preprocessor

A token-stream preprocessor (not line-based): it tokenizes first, so
function-like macro invocations may span lines and `#define NAME (` differs
from `#define NAME(` (adjacency tracked with a `FuncParen` token).

Supported: line splicing and comment removal; object-like and function-like
macros with hide-set ("blue paint") recursion, argument prescan, and
`#define`-adjacency; `__VA_ARGS__`, `__VA_OPT__`, GNU `NAME...`;
`#` stringize and `##` paste (including `, ## __VA_ARGS__`); `#define`/`#undef`;
`#include` (quoted/angled/computed) with `-I` and system dirs;
`#if`/`#elif` full integer constant expressions with `defined`;
`#ifdef`, `#ifndef`, `#elifdef`, `#elifndef`, `#else`, `#endif`;
`#error`, `#warning`, `#line`, `#pragma` (incl. `#pragma once`)/`_Pragma`;
`#embed` with `prefix`/`suffix`/`limit` parameters (`__has_embed`);
`__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`,
`__has_extension`, `__has_feature`, `__has_warning`; `__COUNTER__`.

Predefined: `__STDC__`, `__STDC_VERSION__` (202311L), `__STDC_HOSTED__`,
`__STDC_UTF_16__`/`__STDC_UTF_32__`, target type macros (`__SIZE_TYPE__`,
`__PTRDIFF_TYPE__`, `__INT64_TYPE__`, …), size/endianness macros, and
`__linux__`/`__unix__`/`__ELF__` plus the architecture macro.

`-std=c89|c99|c11|c17|c23|gnu*` selects `__STDC_VERSION__` and gates
standard-spelled features (`typeof`, `_BitInt`, `bool`, `nullptr`, …) to
their standard; GNU spellings and the no-flag default are permissive.
`__STDC_NO_IMAGINARY__` is defined. Scalar `_Atomic` operations
(load/store/exchange/fetch-ops/CAS via `__atomic_*` builtins, so
`<stdatomic.h>` works) and `_Complex` arithmetic (including
`<complex.h>` and `<tgmath.h>` dispatch) are implemented.

### Not implemented / partial

- PIC/shared libraries on ARM32, i386 and RISC-V64 (absolute relocations;
  such executables are linked `-no-pie` with gcc-like drivers)

- `_BitInt(N)`: N <= 128 is implemented (values truncated and
  sign-extended to N bits on assignment, arithmetic, casts, loads and
  `++`/`--`); N > 128 is rejected. `__int128`/`unsigned __int128` arithmetic
  lowers to libgcc helpers (`__multi3`, `__divti3`, ...) on x86-64, AArch64,
  i386 and RISC-V64; on ARM32 the backend emits its own software helpers
  (armhf libgcc provides no TI-mode routines). Returning `__int128` by value
  is not supported on i386/RISC-V64; scalar atomics are unsupported on i386

- `long double`: real 80-bit x87 arithmetic on x86-64 (`.tfloat` data,
  x87 temporaries, correct SysV memory passing); on AArch64/ARM32/i386/
  RISC-V64 it is `Type::F80` (`sizeof`=16/align=16) with arithmetic in `double`
- TLS: `_Thread_local`/`__thread` use a real per-thread model
  (initial-exec on x86-64, global-dynamic on AArch64/ARM32; unsupported on
  i386/RISC-V64)
- `float` arithmetic is performed in `double` precision and rounded
  to single precision when stored
- the built-in linker is freestanding-only (static, no libc/crt files, no
  dynamic linking); hosted programs and anything it cannot handle fall back
  to the external linker with a warning
- inline asm: top-level and statement `asm` forms, plus GNU extended asm
  with outputs/inputs/clobbers: constraints `r`/`l`/`q`/`x`/`y`/`m`/`i`/`n`/`g`
  and x86 fixed registers `a`/`b`/`c`/`d`/`S`/`D`, matching constraints
  (`"0"`), named operands, modifiers (`%b %h %w %k %q %c %n %z`), `%=`,
  memory operands/outputs and callee-saved clobber preservation; `asm goto`
  is rejected with an error; x86 SSE/SSE2 intrinsics
  (`<immintrin.h>`, `__builtin_ia32_*`) and `vector_size` types are
  implemented on x86-64 (AArch64 vector lanes where applicable)
- `_Decimal128` by-value return is not supported on i386; decimal
  operations lower to libgcc BID helpers, so hosted links need libgcc
  (the default gcc-driver link provides it). Conversions between
  `long double` and decimal types go through `double`
- `_Alignas(N)` applied to locals, globals, struct fields, and struct
  types (`struct _Alignas(N) S { ... }` placement, accepted as an
  extension; `_Alignas(N) struct S { ... } v` aligns v, matching gcc);
  object addresses are aligned down at the access site on all targets
- bitfields: packed with self-consistent layout; signed bitfields
  sign-extend; brace and designated initializers pack bits correctly
- variadic function definitions use the standard SysV x86-64 `va_list`
  (24-byte state, 176-byte register save area) and the i386 pointer-to-stack
  `va_list`; `va_start`/`va_arg` inside your own variadic functions is not
  yet implemented on AArch64/ARM32/RISC-V64 (calling variadic library
  functions such as `printf` works on all five targets). On RISC-V64,
  variadic FP arguments are passed by gp position (bits in `a`-registers /
  stack) as the LP64D ABI requires; fixed FP parameters use `fa` registers
- full C++: only a syntax layer is present (`class` → `struct`, access
  specifiers ignored, class name usable as a bare type); no references,
  `::`, namespaces, overloading, templates, `this`, `new`/`delete`, `std::`,
  exceptions, or name mangling
- On ARM32 and i386 `long` is 32-bit (ILP32; RISC-V64 is LP64D); on ARM32
  variadic floating-point arguments use the platform's core-register-pair ABI.

## Benchmarks

Machine: Intel Core i5-13400F, Artix Linux, gcc 16.2.1, clang 23.1.5,
binutils 2.47, Rust 1.100.1. `tests/bench_big.c` has 300 functions / 333 lines.
Reproduce with `sh bench.sh`.

### Compile speed

| Input | crusty | gcc -O0 | gcc -O2 | clang -O0 |
|-------|-----|---------|---------|-----------|
| `bench_big.c` (300 functions) | **22 ms** | 104 ms | 676 ms | 34 ms |
| integer loop (`quicktest.sh`) | **11 ms** | 20 ms | 22 ms | 30 ms |

### Runtime (best of 3)

| Benchmark | crusty | gcc -O0 | gcc -O2 | clang -O2 |
|-----------|-----|---------|---------|-----------|
| `fib(32)` recursion | 10 ms | 13 ms | 3 ms | 6 ms |
| integer loop, 1e8 iterations | 35 ms | 158 ms | 38 ms | 19 ms |
| double loop, 2e7 iterations | 20 ms | 40 ms | 10 ms | 20 ms |

`crusty` is fast to compile and matches or beats `gcc -O0` on integer and
floating-point loops alike (direct xmm evaluation for FP arithmetic).
`-O0`/`-O1`/`-O2` select the optimisation level (constant folding and
algebraic simplification in the parser; small-function inlining, ×2 loop
unrolling, direct register calling, LICM for FP constants and frameless
leaf functions at `-O2`, the default); `gcc -O2` still wins on call-heavy
code such as fib.

### Size

| Build | Size |
|-------|------|
| compiler binary (release) | ~2.5 MB |
| `bench_big.c` binary | ~89 KB |

## Correctness tests

`tests/run_tests.sh` runs 106 regression programs (arithmetic, control flow,
pointers, arrays, structs/unions, typedefs/function pointers, globals,
preprocessor, C11/C23, variadic calls, linked list, sorting/sieve/matrix,
C++ syntax layer, initializers, bitfields, `goto`, VLAs, static locals,
`long double`, compound literals, designated
initializers, global/string array initializers, large struct returns,
`_Alignas` layout, `float` precision, TLS pthreads, inline asm,
`__int128`/`_BitInt(<=128)`, and crusty<->gcc mixed-ABI objects). It also runs 10 negative
tests (invalid code must be rejected), assembles the output for x86-64/AArch64/ARM32/LoongArch64, and links a freestanding
program with `as`+`ld`, `clang`+`ld.lld`, and the internal linker (no libc, no gcc).
Unit tests live in the sources (`cargo test`, 13 tests).

- x86-64: 106/106 regression tests pass and match `gcc`/`g++` reference output.
- Differential fuzzing: 100/100 random integer programs, 50/50 random
  double programs (`tests/fuzz.py`, `tests/fuzz_float.py`), and `tests/fuzz_diff.py`
  (`-O0`/`-O2` against `gcc`) match reference output.
- AArch64, ARM32, i386, RISC-V64 and LoongArch64: CI cross-builds and links the portable
  subset under `cross-runtime` (`qemu-user` for AArch64/ARM32/i386/RISC-V64; object &
  freestanding checks for LoongArch64).
- Real-world C codebases verified on x86-64: `chibicc` (`make test`), `sqlite3` (`sqlite3.c` + `shell.c`), `miniz`, `linenoise`, `stb_image.h`, and `FFmpeg 9.1`.

### Real-world build: FFmpeg 9.1

All seven static libraries (`libavutil`, `libavcodec`, `libavformat`,
`libavfilter`, `libavdevice`, `libswresample`, `libswscale`) build with
`crusty`: 245 translation units, `make -j1` exits 0.

A small program linked against them opens a WAV file, probes the format, reads
packets, finds and opens the `pcm_s16le` decoder, and decodes all samples. Its
output matches the same program built with GCC: both decode 4 frames / 2000
samples with identical checksums.

The `ffmpeg` command-line tool builds as well: `make ffmpeg` links `ffmpeg_g`
and strips it. On a WAV fixture it behaves identically to the GCC build: same
stream mapping and metadata (`Lavc63.24.100 pcm_s16le`), same progress output
(`time=00:00:00.25`, `out_time_us=250000`, `bitrate=N/A`) and the remuxed WAV
files are byte-for-byte identical.

Limitations: the build uses `--disable-asm --disable-inline-asm
--disable-x86asm` and a single-threaded `stdatomic.h` shim, and only the
WAV/PCM path was exercised at runtime (`pcm_s16le`, `anull`, `null` and `wav`).

### musl / GNU-free

The compiler binary is Rust and does not require a GNU C compiler. Its output
is standard System V / AAPCS32 / LP64D assembly: the freestanding test links it with
plain `as`+`ld`, or with clang's integrated assembler + `ld.lld`, and runs
without any libc. For hosted programs it still needs a C library and an
assembler/linker. `musl-1.2.5` builds cleanly with `crusty` (`crt1.o`/`libc.a`),
and hosted C programs compiled with `crusty` link against `musl` via `ld.lld`
and run without any GNU tools or libraries.

## License

ISC. See `LICENSE`.
