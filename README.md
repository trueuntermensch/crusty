> **Languages:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

# crusty — a small C compiler in Rust

`crusty` is a compact C99-subset compiler written in Rust (~6k lines including
three backends), with partial C11/C17/C23 support and a full token-stream
preprocessor. It emits GNU
assembly for **x86-64**, **AArch64** and **ARM32**, and delegates
assembly/linking to the system toolchain, which keeps the compiler small and
portable across Linux/BSD.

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
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm
```

Cross-compilation uses the target's usual driver (`aarch64-linux-gnu-gcc`,
`arm-linux-gnueabihf-gcc`) or any `--linker` that understands the emitted
assembly. `--target=arm` follows AAPCS32 with 32-bit `long`.

## Architecture

| Stage | File | Notes |
|-------|------|-------|
| Preprocessor | `src/preproc.rs` | line-based macros, conditionals, includes |
| Lexer | `src/lexer.rs` | tokenizer, string escapes/concatenation, literals |
| Parser | `src/parser.rs` | recursive descent, symbol table, struct layout |
| AST | `src/ast.rs` | types, expressions, statements, sizes/alignment |
| Codegen | `src/codegen.rs` | target-independent AST walk over a stack machine |
| Backends | `src/backend/{x86_64,aarch64,arm}.rs` | instruction selection, ABI, peepholes |
| Driver | `src/main.rs` | CLI, invokes the assembler/linker |

Value model: expression results live in the accumulator (`%rax`, `x0`, or
`r0:r1`). Binary operators evaluate the left operand, push it, evaluate the
right, and pop the left into the second register, so `acc = right`,
`second = left` and no operand swap is needed. Floating point uses the same
convention with `xmm0`/`xmm1`. Spilled locals live in stack slots; the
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
  function definitions, variadic calls and definitions
  (`va_start`/`va_arg`/`va_end`/`va_copy`), `static` locals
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
- struct arguments; struct returns of any size (sret for >8 bytes)
- bitfields, `goto`, `_Alignas(N)`, `static` locals, VLA `int a[n]` (`alloca`)
- calling libc directly (declare it yourself, e.g. `int printf(const char*, ...);`)

C11/C23 additions: `_Bool`/`bool` (with 0/1 normalization), `_Static_assert`
(verified), `_Noreturn`, `_Thread_local`, `_Alignof`, `_Alignas`, `_Generic`,
`_Atomic`, `constexpr`, `typeof`, `nullptr`, `true`/`false`,
`static_assert`, `[[...]]`, `__attribute__`. C17 needs nothing extra.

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
`#error`, `#warning`, `#line`, `#pragma`/`_Pragma`; `#embed` (`__has_embed`);
`__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`,
`__has_extension`, `__has_feature`, `__has_warning`; `__COUNTER__`.

Predefined: `__STDC__`, `__STDC_VERSION__` (202311L), `__STDC_HOSTED__`,
`__STDC_UTF_16__`/`__STDC_UTF_32__`, target type macros (`__SIZE_TYPE__`,
`__PTRDIFF_TYPE__`, `__INT64_TYPE__`, …), size/endianness macros, and
`__linux__`/`__unix__`/`__ELF__` plus the architecture macro.

Missing: `#embed` `prefix`/`suffix`/`limit` parameters.

### Not implemented / partial

- `_BitInt(N)`: mapped to `_Bool`/`char`/`short`/`int`/`long` storage,
  arithmetic not truncated to N bits

- `long double` (`Type::F80`, `sizeof`=16/align=16, arithmetic in `double`,
  no 80/128-bit precision)
- real `_Atomic`/`_Thread_local` semantics; `float` arithmetic is performed
  in `double` precision and rounded to single precision when stored
- `_Alignas(N)` applied to locals, globals, and struct fields (power-of-two N);
  `_Alignas(64)`+ stack locals realign on x86-64 (limited on AArch64/ARM32);
  struct-level `_Alignas` before `struct` is not honored
- bitfields: packed bitfields with self-consistent layout; signed
  bitfields sign-extend; bitfields in brace initializers are not guaranteed
- passing structs larger than 8 bytes **by value** as arguments
  (return them, or pass a pointer)
- variadic function definitions use the standard SysV x86-64 `va_list`
  (24-byte state, 176-byte register save area); AArch64/ARM32 `va_list`
  layouts are emitted but not validated at runtime
- full C++: only a syntax layer is present (`class` → `struct`, access
  specifiers ignored, class name usable as a bare type); no references,
  `::`, namespaces, overloading, templates, `this`, `new`/`delete`, `std::`,
  exceptions, or name mangling
- On ARM32 `long` is 32-bit; variadic floating-point arguments use the
  platform's core-register-pair ABI.

## Benchmarks

Machine: Intel Core i5-13400F, Artix Linux, gcc 16.2.1, clang 23.1.5,
binutils 2.47, Rust 1.100.0. `tmp/bench_big.c` has 300 functions / 333 lines.

### Compile speed

| Input | crusty | gcc -O0 | gcc -O2 | clang -O0 |
|-------|-----|---------|---------|-----------|
| `bench_big.c` (300 functions) | **32 ms** | 123 ms | 635 ms | 56 ms |
| integer loop (`quicktest.sh`) | **13 ms** | 24 ms | 30 ms | 34 ms |

### Runtime (best of 3)

| Benchmark | crusty | gcc -O0 | gcc -O2 | clang -O2 |
|-----------|-----|---------|---------|-----------|
| `fib(32)` recursion | 14 ms | 13 ms | 5 ms | 10 ms |
| integer loop, 1e8 iterations | 41 ms | 132 ms | 41 ms | 54 ms |
| double loop, 2e7 iterations | 133 ms | 37 ms | 12 ms | 19 ms |

`crusty` is fast to compile and competitive with `gcc -O0` on integer code;
FP-heavy loops remain slower because `float`/`double` operations go through
the accumulator model and there is no FP-native optimization.

### Size

| Build | Size |
|-------|------|
| compiler binary (release) | ~1.0 MB |
| `bench_big.c` binary | ~60 KB |

## Correctness tests

`tmp/run_tests.sh` runs 30 regression programs (arithmetic, control flow,
pointers, arrays, structs/unions, typedefs/function pointers, globals,
preprocessor, C11/C23, variadic calls, linked list, sorting/sieve/matrix,
C++ syntax layer). It also runs 20 known-gap probes (all now pass), 2 negative
tests, assembles the output for all three targets, and links a freestanding
program with `as`+`ld` and `clang`+`ld.lld` (no libc, no gcc).

- x86-64: 30/30 regression tests pass and match `gcc`/`g++` reference output.
- Differential fuzzing: 100/100 random integer programs and 50/50 random
  double programs match `gcc -O0` (`tmp/fuzz.py`, `tmp/fuzz_float.py`).
- AArch64 and ARM32: all 30 tests compile and their assembly is accepted by
  `clang --target=...`; runtime execution was not possible in this environment
  (no qemu-user or cross sysroot installed).

Gap probes cover initializers, bitfields, `goto`, VLAs, static locals,
`long double`, compound literals, designated
initializers, global/string array initializers, large struct returns,
`_Alignas` layout, and `float` precision.

### Real-world build: `wi`

`crusty` builds the `wi` Wikipedia reader (`wi.c`, libcurl + POSIX.1-2008)
against the system glibc headers:

```sh
cd tmp/wi
/home/darling/crusty/target/release/crusty wi.c -o wi-crusty -lcurl
```

`-v`, `-h`, no arguments, `-z`, `-q`, `-i`, `-w 40`, `-l en|de`, and a live
`-l en London` network fetch all produce byte-identical output and exit codes
to the `cc -O2` reference binary. This required fixing, among others:
`long int`/`size_t` width, `extern` declarations (no local storage for
`stdin`/`stdout`/`stderr`), array-parameter decay (`char *argv[]`), struct
string-member initializers, and the ternary common type.

### Real-world build: FFmpeg 9.1

All seven FFmpeg 9.1 static libraries build with `crusty` on x86-64:

```
libavutil.a  libavcodec.a  libavformat.a  libavfilter.a
libavdevice.a  libswresample.a  libswscale.a
```

245 translation units, `make -j1` exits 0. A program linked against them runs:

```sh
crusty -I build -I ffmpeg-9.1 demo.c \
  -Lbuild/libavformat ... -lavformat -lavcodec -lavfilter \
  -lswscale -lswresample -lavutil -lm -o demo && ./demo
```

The full demux/decode path works at runtime: `avformat_open_input` (auto-detect
and explicit `wav`), `avformat_find_stream_info`, `av_read_frame` (4 packets /
4000 bytes of the sample), `avcodec_find_decoder` + `avcodec_open2` with
`pcm_s16le`, and `avcodec_send_packet`/`avcodec_receive_frame` (4 frames, 2000
samples). `av_log`, `av_strerror`, `av_fifo_*`, `av_dict_*`, `av_strdup`,
`avio_*`, the probe API, and the version functions were checked too. Configure
is invoked with `--disable-asm --disable-inline-asm --disable-x86asm
--disable-pthreads --disable-everything`; the CLI programs are not built.
Fixing this required `-P` in the driver (FFmpeg's `test_cpp` checks),
parenthesized function-type typedefs, tentative-definition merging, `__func__`,
`.globl` for non-static data, 16-byte stack alignment on indirect calls,
resolving `sizeof` for forward-declared structs, and packed bitfield
initializers.

### musl / GNU-free

The compiler binary is Rust and does not require a GNU C compiler. Its output
is standard System V / AAPCS assembly: the freestanding test links it with
plain `as`+`ld`, or with clang's integrated assembler + `ld.lld`, and runs
without any libc. For hosted programs it still needs a C library and an
assembler/linker. musl was not installed and could not be downloaded in this
environment, so a musl build was not verified empirically; the intended route
is `-I /path/to/musl/include` plus linking against musl (e.g. `musl-gcc`, or
`ld` with musl's `crt1.o`/`libc.a`).

## License

MIT
