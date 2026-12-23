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

- **Targets (7)**: `x86_64`, `aarch64`, `arm` (AAPCS32), `i386` (ILP32), `riscv64` (LP64D), `loongarch64` (LP64D), **`ppc64le`** (ELFv2 ABI).
- **C standard**: C99/C11/C17/C23 core (`-std=c89|c99|c11|c17|c23|gnu*`) — scalars, pointers, arrays, structs/unions with padding, designated & compound initializers, bitfields, `goto`, VLAs, `static` locals, function pointers, variadic calls (`va_list` defs on x86-64/i386), `_Bool`, `_Static_assert`, `_Alignas`/`_Alignof`, `_Generic`, `_Atomic`, `_Thread_local`, `_Complex`, `_BitInt(<=128)`, `__int128`, `auto`, `constexpr`, `typeof`, `nullptr`, `[[...]]`, `__attribute__`, `_Decimal32/64/128`.
- **Preprocessor**: full token-stream preprocessor (`#if`/`#elif`, `__VA_ARGS__`/`__VA_OPT__`, `#`/`##`, `#embed`, `#pragma once`, `__has_include`/`__has_attribute`/`__has_builtin`, `-M`/`-MM`/`-MD`/`-MMD`, `-E -dM`).
- **Extensions**: GNU builtins (`__builtin_expect`, `__builtin_constant_p`, `__builtin_object_size`, `__builtin_offsetof`, etc.), extended inline asm (incl. `.pushsection`/`.popsection`/`.previous`), x86 SSE/SSE2 intrinsics & `vector_size`.
- **Optimizer & codegen**: CFG IR pipeline (`src/ir.rs`, `src/ir_codegen.rs`) with const/copy prop, CSE, DCE, LICM, linear-scan register allocation, frameless leaf functions, shrink-wrapping, tail-call / binary-TRE elimination, branching inlining, and 4-wide SSE2 loop vectorization; `.bss`/`.rodata` sections with `.type @object`/`.size`.
- **Toolchain**: built-in ELF assembler for all 7 targets, built-in static linker with native `--gc-sections` (`-nostdlib`), x86-64 `-shared`/`-fPIC` and `-g` debug info, plus kernel/freestanding flags (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry`, `-r`, `-T`).

See [docs/DETAILS.md](docs/DETAILS.md) for per-target ABI notes, preprocessor details, and known limitations.

## Tests

- `cargo test --release`: 14 unit tests (lexer, cpp, layout, IR).
- `bash tests/run_tests.sh`: 110 regression tests, 14 negative tests, `-M`/`-MM`, `-shared`, mixed ABI, `-std=*`, 7 assembly checks, 3 freestanding link checks, `-O0`/`-O2` checks.
- On `ppc64le`, ELF64 ELFv2 object and static executable generation is verified with `readelf` (no `qemu-ppc64le` on host).

## License

ISC. See `LICENSE`.
