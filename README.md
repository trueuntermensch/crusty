> **Languages:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

<div align="center">
  <img src="cool-logo.webp" alt="crusty logo" width="240" />
  <h1>crusty — a small C compiler in Rust</h1>
</div>

`crusty` is a compact C compiler written in Rust (~53k lines including
seven backends), with a full token-stream preprocessor. It emits GNU
assembly for **x86-64**, **AArch64**, **ARM32**, **i386**, **RISC-V64**, **LoongArch64** and **PowerPC64 LE**, assembles
its own output with a built-in assembler (ELF objects written directly, including x86 VEX/EVEX for AVX/AVX2/AVX-512), links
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
# binary: target/release/crusty (~5.0 MB with all 7 targets)

# Single-target / embedded builds (smaller binary):
cargo build --release --no-default-features --features x86_64   # ~4.1 MB (-17%)
cargo build --release --no-default-features --features riscv64  # ~3.7 MB (-26%)
cargo build --release --no-default-features --features "x86_64,aarch64"
```

Available feature flags: `all-targets` (`default`), `x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`.

## Usage

```sh
crusty hello.c                     # -> hello.out (x86-64 by default)
crusty hello.c -o hello            # explicit output
crusty hello.c -S                  # emit assembly only (hello.out.s)
crusty hello.c --keep-asm          # keep the .s next to the executable
crusty hello.c --parse-only        # front end only (syntax check)
crusty hello.c --linker=clang      # choose the assembler/linker driver
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm | i386 (or x86) | riscv64 | loongarch64 | ppc64le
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
| Backends | `src/backend/{x86_64,aarch64,arm,i386,riscv64,loongarch64,ppc64}.rs` | instruction selection, ABI, peepholes |
| Assembler | `src/asm.rs`, `src/asm/*.rs`, `src/elf.rs` | built-in ELF assembler for all 7 targets (incl. `src/asm/x86_vex.rs` for AVX/AVX2/AVX-512/FMA3/BMI1/2) |
| Linker | `src/link.rs`, `src/dynlink.rs` | built-in static linker with `--gc-sections` (`-nostdlib`), x86-64 dynamic linking/`-shared` |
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

- **Targets (7)**: `x86_64`, `aarch64`, `arm` (AAPCS32), `i386`/`x86` (ILP32), `riscv64` (LP64D), `loongarch64` (LP64D), **`ppc64le`** (ELFv2 ABI).
- **C standard**: C99/C11/C17/C23 core (`-std=c89|c99|c11|c17|c23|gnu*`) — scalars, pointers, arrays, structs/unions with padding, designated & compound initializers, bitfields, `goto`, VLAs, `static` locals, function pointers, variadic functions (`va_list` on all 7 targets), `_Bool`, `_Static_assert`, `_Alignas`/`_Alignof`, `_Generic`, `_Atomic` (all 7 targets), `_Thread_local` (all 7 targets), `_Complex`, `_BitInt(<=128)`, `__int128` (all 64-bit targets + ARM32), `auto`, `constexpr`, `typeof`, `nullptr`, `[[...]]`, `__attribute__`, `_Decimal32/64/128`.
- **Preprocessor**: full token-stream preprocessor (`#if`/`#elif`, `__VA_ARGS__`/`__VA_OPT__`, `#`/`##`, `#embed`, `#pragma once`, `__has_include`/`__has_attribute`/`__has_builtin`, `-M`/`-MM`/`-MD`/`-MMD`, `-E -dM`).
- **Extensions**: GNU builtins (`__builtin_expect`, `__builtin_constant_p`, `__builtin_object_size`, `__builtin_offsetof`, etc.), extended inline asm (incl. `.pushsection`/`.popsection`/`.previous`), x86 SSE/SSE2/AVX/AVX2/AVX-512/FMA3/BMI1/2 & `vector_size`.
- **Optimizer & codegen**: CFG IR pipeline (`src/ir.rs`, `src/ir_codegen.rs`, x86-64) with const/copy prop, CSE, DCE, LICM, linear-scan register allocation; callee-saved GPR regalloc (`nregs`), frameless leaf functions, tail-call elimination, `f32_round`, and `alloca` on **all 7 targets**; callee-saved FP regalloc (`nfregs` & `fconst_save`) on all 6 applicable targets (excl. x87-only `i386`); 80-bit `long double` (`f80`) on `x86_64` and `i386`; 4-wide SSE2 loop vectorization; `.bss`/`.rodata` sections with `.type`/`.size` (`%` on ARM32).
- **Toolchain**: built-in ELF assembler for all 7 targets (incl. x86 VEX/EVEX in `src/asm/x86_vex.rs` and AArch64 GOT relocations), built-in static linker with native `--gc-sections` (`-nostdlib`), `-fPIC` on all 7 targets, x86-64 `-shared`/`-g` debug info, Cargo feature flags to strip unused targets, plus kernel/freestanding flags (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry`, `-r`, `-T`).
- **libgcc independence**: `__int128` helpers, i386 64-bit div/mod, ARM `u64->f64`, and `_Complex` division are self-contained (no `__div*c3` dependency). Only `_Decimal32/64/128` (`__bid_*`) still calls libgcc helpers.

See [docs/DETAILS.md](docs/DETAILS.md) for per-target ABI notes, preprocessor details, and known limitations.

## Tests

- `cargo test --release`: 14 unit tests (lexer, cpp, layout, IR).
- `bash tests/run_tests.sh`: 110 regression tests, 14 negative tests, `-M`/`-MM`, `-shared`, mixed ABI, `-std=*`, 7 assembly checks, 3 freestanding link checks, `-O0`/`-O2` checks.
- On `ppc64le`, ELF64 ELFv2 object and static executable generation is verified with `readelf` (no `qemu-ppc64le` on host).

## License

ISC. See `LICENSE`.
