# crusty — Technical Details

Detailed notes moved out of `README*.md` to keep the top-level documentation concise.

## Targets & ABIs

| Target | `--target=` | ABI | `long` | Assembler / Linker |
|--------|-------------|-----|--------|--------------------|
| x86-64 | `x86_64` | SysV AMD64 | 64-bit | built-in asm + static/dynamic linker, `-shared`/`-fPIC` |
| AArch64 | `aarch64` | AAPCS64 (LP64) | 64-bit | built-in asm + static linker |
| ARM32 | `arm` | AAPCS32 (hard-float) | 32-bit | built-in asm + static linker |
| i386 | `i386` | ILP32 cdecl (x87 FP) | 32-bit | built-in asm + static linker |
| RISC-V64 | `riscv64` | LP64D | 64-bit | built-in asm + static linker |
| LoongArch64 | `loongarch64` | LP64D | 64-bit | built-in asm + static linker |
| PowerPC 64 LE | `ppc64le` (`ppc64`, `ppc`) | ELFv2 (`e_flags = 2`) | 64-bit | built-in asm + static linker |

## Preprocessor

Token-stream preprocessor (not line-based): tokenization runs first, so function-like macro invocations can span lines and `#define NAME (` differs from `#define NAME(` (tracked with `FuncParen`).

- Line splicing, comment removal, object-like and function-like macros with hide-set recursion and argument prescan.
- `__VA_ARGS__`, `__VA_OPT__`, GNU `NAME...`, `#` stringize, `##` paste (including `, ## __VA_ARGS__`).
- `#define`/`#undef`, `#include` (quoted/angled/computed), `-I`/`-isystem`, `#if`/`#elif` integer constant expressions with `defined`, `#ifdef`/`#ifndef`/`#elifdef`/`#elifndef`/`#else`/`#endif`.
- `#error`, `#warning`, `#line`, `#pragma` (incl. `#pragma once`), `_Pragma`, `#embed` with `prefix`/`suffix`/`limit` (`__has_embed`).
- Queries: `__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`, `__has_extension`, `__has_feature`, `__has_warning`, `__COUNTER__`.
- Predefined macros: `__STDC__`, `__STDC_VERSION__`, `__STDC_HOSTED__`, `__STDC_UTF_16__`, `__STDC_UTF_32__`, target type/size/endianness macros, `__linux__`/`__unix__`/`__ELF__`, and architecture macros (incl. `__powerpc64__`/`_CALL_ELF=2` on `ppc64le`).
- `-std=c89|c99|c11|c17|c23|gnu*` selects `__STDC_VERSION__` and gates standard-spelled features; GNU spellings and the no-flag default are permissive.

## Language & ABI Notes / Limitations

- **PIC / shared libraries**: `-shared`/`-fPIC` uses GOT-based addressing on x86-64; ARM32/i386/RISC-V64 link `-no-pie` with absolute relocations.
- **`_BitInt(N)` & `__int128`**: `_BitInt(N <= 128)` is supported (truncated/sign-extended on assignment, arithmetic, casts, loads, and `++`/`--`); `N > 128` is rejected. `__int128` lowers to libgcc/local helpers depending on target; returning `__int128` by value is unsupported on i386/RISC-V64.
- **`long double`**: real 80-bit x87 arithmetic on x86-64 (`.tfloat` data, x87 temporaries, SysV memory passing); `Type::F80` (`sizeof = 16`, `align = 16`) with `double` arithmetic on AArch64/ARM32/i386/RISC-V64.
- **`float`**: computed in `double` precision and rounded to single precision on store.
- **Atomics**: scalar `_Atomic` operations via `__atomic_*` builtins (`<stdatomic.h>`); unsupported on i386.
- **TLS**: `_Thread_local`/`__thread` uses initial-exec on x86-64 and global-dynamic on AArch64/ARM32; unsupported on i386/RISC-V64.
- **`_Alignas(N)`**: locals, globals, struct fields, and struct types (`struct _Alignas(N) S { ... }`); stack realignment for `_Alignas(64)` works on x86-64.
- **Bitfields**: packed with self-consistent layout; signed bitfields sign-extend; brace and designated initializers pack bits properly.
- **Variadic functions**: calling variadic functions works on all targets. Inside user-defined variadic functions, `va_start`/`va_arg` use SysV x86-64 `va_list` (24-byte state, 176-byte register save area) and i386 stack-pointer `va_list`; not yet implemented on AArch64/ARM32/RISC-V64/LoongArch64/PPC64LE.
- **Inline asm**: top-level and statement `asm`, plus GNU extended asm with outputs/inputs/clobbers (`r`/`l`/`q`/`x`/`y`/`m`/`i`/`n`/`g`, fixed x86 `a`/`b`/`c`/`d`/`S`/`D`, matching `"0"`, named operands, modifiers `%b %h %w %k %q %c %n %z`, `%=`, memory operands, callee-saved clobber saves). Internal assembler supports `.pushsection`, `.popsection`, `.previous`.
- **Decimal floats**: `_Decimal32/64/128` lower to libgcc BID helpers; `_Decimal128` by-value return is unsupported on i386.
- **C++**: syntax layer only (`class` -> `struct`, access specifiers ignored); no references, namespaces, overloading, templates, `this`, `new`/`delete`, `std::`, exceptions, or name mangling.

## Built-in Assembler, Linker & Kernel Flags

- **Assembler (`src/asm.rs`, `src/asm/*.rs`)**: encodes ELF objects directly for all 7 targets, including `.pushsection`/`.popsection`/`.previous` and `R_X86_64_PLT32` / `cdq` fixes. Unsupported raw user instructions fall back to the external assembler.
- **Linker (`src/link.rs`, `src/dynlink.rs`)**: freestanding static linker with on-demand `.a` archive pulling and native `--gc-sections` BFS reachability pruning from `_start`/`main` and init/fini/note/`eh_frame` sections. `-r` (with `-no-pie`) and `-T script.ld` delegate to the external linker.
- **Optimization pipeline (`src/ir.rs`, `src/ir_codegen.rs`, `src/codegen.rs`)**: CFG IR with constant/copy propagation, CSE, DCE, and LICM; linear-scan register allocation; frameless leaf functions; shrink-wrapping prologue; accumulator tail-recursion elimination; 4-wide SSE2 vectorization for FP reciprocal sums and `int64` xor-shift loops (disabled under `-mno-sse`).
- **Kernel/freestanding flags**: `-mno-sse*`, `-mno-mmx`, `-mno-avx*`, `-mno-3dnow`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry=N,M`, `-mpreferred-stack-boundary=`, `-mindirect-branch`, `-mfunction-return=`, `-fno-delete-null-pointer-checks`, `-fconserve-stack`, `-fno-strict-overflow`, `-Werror=...`.

## Test Suite

- `cargo test --release`: 14 unit tests (lexer, preprocessor, AST layout, IR pipeline).
- `tests/run_tests.sh`: 110 regression tests, 14 negative tests, `-M`/`-MM` dependency checks, `-shared` test, mixed `crusty`<->`gcc` ABI test, `-std=*` mode checks, 7 assembly targets (incl. NEON/RVV), 3 freestanding link modes (`as+ld`, `clang+lld`, internal linker), and `-O0`/`-O2` smoke tests.
- Differential fuzzing: `tests/fuzz.py`, `tests/fuzz_float.py`, `tests/fuzz_diff.py`.
