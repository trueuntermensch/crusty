> **Idiomas:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

<div align="center">
  <img src="cool-logo.webp" alt="crusty logo" width="240" />
  <h1>crusty — un compilador de C compacto en Rust</h1>
</div>

`crusty` es un compilador de C compacto escrito en Rust (~69k líneas con siete backends y soporte básico de C++) y un preprocesador token-stream completo. Emite
código máquina ELF **directamente desde el CFG IR** (sin pasar por `.s`, mediante `src/ir_x86_emit.rs` en x86-64 y `src/ir_direct.rs` en AArch64/ARM32/i386/RISC-V64/LoongArch64/PPC64LE)
y ensamblador GNU para **x86-64**, **AArch64**, **ARM32**, **i386**, **RISC-V64**, **LoongArch64** y **PowerPC64 LE**; ensambla
su propia salida con un ensamblador integrado (escribe objetos ELF directamente, incl. x86 VEX/EVEX para AVX/AVX2/AVX-512),
enlaza los programas freestanding con un enlazador integrado y delega el enlazado
hosted a la cadena de herramientas del sistema, lo que mantiene
al compilador compacto y portable entre Linux/BSD.

## ¿por qué?

odio GNU. código heredado viejo que apenas funciona en tu máquina siempre es peor que algo nuevo y rápido.
en mi opinión gcc/clang son demasiado grandes y pesados.
cuanto menos código tenemos, menos vulnerabilidades hay y más rápido compilamos.
la seguridad de memoria, legibilidad del código, etc. también importan.
intentaré alcanzar el rendimiento de gcc con una base de código mucho más pequeña, aunque todavía falta para usarlo a diario.

## Resumen de rendimiento

Proyectos reales en C sobre Intel i5-13400F, `gcc 16.2.1`, `clang 23.1.7`, `crusty 0.11.5` (compilación / ejecución, mediana):

| Proyecto (carga) | `crusty` (compilación / ejecución) | `gcc -O2` | `clang -O2` |
|---|---:|---:|---:|
| **`sqlite3` 3.46.1** (compilación + 30k filas SQL) | **2,725 ms** / 208 ms | 25,026 ms / 42 ms | 12,018 ms / 46 ms |
| **`miniz`** (4 TUs + 20×256 KB compress/decompress) | **310 ms** / 56 ms | 1,724 ms / 12 ms | 729 ms / 11 ms |
| **`stb_image`** (PNG 512×512 encode + 10× decode) | **346 ms** / 189 ms | 2,415 ms / 24 ms | 1,305 ms / 23 ms |
| **`chibicc`** (compilación + suite `make test`) | **468 ms** / 2,151 ms | 1,747 ms / 1,990 ms | 831 ms / 2,161 ms |

Destacados: compilación **3.7×–9.2× más rápida** que `gcc -O2` y **1.8×–4.4× más rápida** que `clang -O2` en proyectos reales (incluido `sqlite3.c` de ~250k líneas), y ejecución en `chibicc` ya a la par/por delante de `clang -O2` (`2,151 ms` vs `2,161 ms`). En `0.12.0` (`TypeId`/`TypeInterner`, `AstArena`, IR `F32`/`F64`, TUs en paralelo), `sqlite3.c -O2` compila en **3.00s** frente a **8.93s** de `clang -O2` y **19.46s** de `gcc -O2`.

## Compilación

```sh
cargo build --release
# binario: target/release/crusty (~5.0 MB con los 7 destinos)

# Compilaciones por destino / embedded (binario más pequeño):
cargo build --release --no-default-features --features x86_64   # ~4.1 MB (-17%)
cargo build --release --no-default-features --features riscv64  # ~3.7 MB (-26%)
cargo build --release --no-default-features --features "x86_64,aarch64"
```

Feature flags disponibles: `all-targets` (`default`), `x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`, `cxx` (`default`, crate de soporte C++ `crates/crusty-cxx`), `dwarf` (`default`, depuración DWARF v4), `vex`/`no-vex` (`vex` en `default`, codificador x86 VEX/EVEX), `decimal` (`default`, runtime `_Decimal32/64/128`), `dynlink` (`default`, enlazador dinámico integrado). También incluye `--profile embedded` (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`).

## Uso

```sh
crusty hello.c                     # -> hello.out (x86-64 por defecto)
crusty hello.c -o hello            # salida explícita
crusty hello.c -S                  # solo emitir ensamblador (hello.out.s)
crusty hello.c --keep-asm          # conservar el .s junto al ejecutable
crusty hello.c --parse-only        # solo front-end (comprobación de sintaxis)
crusty hello.c --linker=clang      # elegir el driver ensamblador/enlazador
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm | i386 (o x86) | riscv64 | loongarch64 | ppc64le
```

La compilación cruzada usa el driver habitual del destino
(`aarch64-linux-gnu-gcc`, `arm-linux-gnueabihf-gcc`, `riscv64-linux-gnu-gcc`, `loongarch64-linux-gnu-gcc`;
en i386, `gcc -m32`) o cualquier `--linker`
que entienda el ensamblador emitido. `--target=arm` sigue AAPCS32 con `long`
de 32 bits; i386 es ILP32 con argumentos por pila (cdecl) y FP x87; RISC-V64 y LoongArch64
siguen LP64D. Prueba rápida: `./quicktest.sh`.

## Arquitectura

| Etapa | Archivo | Notas |
|-------|---------|-------|
| Preprocesador | `src/cpp.rs` | macros token-stream, condicionales e includes |
| Léxico | `src/lexer.rs` | tokenizador, escapes y concatenación de strings |
| Parser | `src/parser/{mod,types,expr,stmt,decl,sema,intrinsics,inline_asm,attr}.rs` | descenso recursivo, tabla de símbolos, layout de struct, internado `TypeId` |
| AST | `src/ast.rs` | `TypeId`/`TypeInterner`, `AstArena<T>`, expresiones, sentencias, tamaños/alineación |
| C++20 | `crates/crusty-cxx/` | crate opcional de frontend C++20 (feature `cxx`) |
| IR y opt. | `src/ir.rs`, `src/ir_codegen.rs`, `src/ir_aarch64.rs`, `src/ir_riscv64.rs`, `src/ir_x86_emit.rs`, `src/ir_direct.rs` | CFG IR (`F32`/`F64` + SSA entero), GVN, TBAA, prop. de constantes/copias, DSE, strength reduction, CSE, DCE, LICM, vectorización SSE2/AVX2, live-range splitting, emisores ELF directos |
| Codegen | `src/codegen/{mod,globals,inline_asm,fast_x64,stmt,expr,complex,simd}.rs` | recorrido de AST independiente del destino + escritor ELF directo (`finish_elf`) |
| Backends | `src/backend/{x86_64,aarch64,arm,i386,riscv64,loongarch64,ppc64}.rs` | selección de instrucciones, ABI, peepholes |
| Ensamblador | `src/asm.rs`, `src/asm/*.rs`, `src/elf.rs` | ensamblador ELF integrado para los 7 destinos (incl. `src/asm/x86_vex.rs` para AVX/AVX2/AVX-512/FMA3/BMI1/2) |
| Enlazador | `src/link.rs`, `src/dynlink.rs` | enlazador estático integrado con `--gc-sections` (`-nostdlib`), enlazado dinámico/`-shared` en x86-64 |
| Driver | `src/main.rs` | CLI, invoca ensamblador/enlazador |

Modelo de valores: el resultado queda en el acumulador (`%rax`/`eax`, `x0`,
`r0:r1` o `a0`); `acc = derecha`, `segundo = izquierda`. Los temporales viven en la
pila. Backend x86-64: mini asignador de registros (`r12`–`r15` para enteros,
`xmm8`–`xmm11` para `double`, solo en funciones con bucles, excluye `&x` y
FP32) + pase peephole (fusión comparación+salto, `push`/`pop`, `incq`,
reducción de `*2^n`, formas `x += e`, limpieza XMM). No hay asignación
completa ni inlining.

## Subconjunto soportado

- **Destinos (7)**: `x86_64`, `aarch64`, `arm` (AAPCS32), `i386` (ILP32), `riscv64` (LP64D), `loongarch64` (LP64D), **`ppc64le`** (ELFv2 ABI).
- **Estándar C**: núcleo C99/C11/C17/C23 (`-std=c89|c99|c11|c17|c23|gnu*`) — escalares, punteros, arrays, structs/unions con padding, inicializadores designados y compuestos, bitfields, `goto`, VLA, locales `static`, punteros a función, llamadas variádicas (`va_list` en definiciones en x86-64/i386), `_Bool`, `_Static_assert`, `_Alignas`/`_Alignof`, `_Generic`, `_Atomic`, `_Thread_local`, `_Complex`, `_BitInt(<=128)`, `__int128`, `auto`, `constexpr`, `typeof`, `nullptr`, `[[...]]`, `__attribute__`, `_Decimal32/64/128`.
- **C++ básico** (`--features cxx`, activado por defecto): `.cpp`/`.cc`/`.cxx`/`-x c++`, `-std=c++11..23`, `__cplusplus`, cabeceras `<c*>` (`<cstdio>`, `<cstdint>`, etc.), `extern "C"`, `namespace`, `using`, `class`, `new`/`delete`, `std::`, `bool`/`nullptr`/`noexcept`.
- **Preprocesador**: token-stream completo (`#if`/`#elif`, `__VA_ARGS__`/`__VA_OPT__`, `#`/`##`, `#embed`, `#pragma once`, `__has_include`/`__has_attribute`/`__has_builtin`, `-M`/`-MM`/`-MD`/`-MMD`, `-E -dM`).
- **Extensiones**: builtins GNU (`__builtin_expect`, `__builtin_constant_p`, `__builtin_object_size`, `__builtin_offsetof`, etc.), asm inline extendido (incl. `.pushsection`/`.popsection`/`.previous`), intrínsecos x86 SSE/SSE2 y `vector_size`.
- **Optimizador y codegen**: pipeline CFG IR (`src/ir.rs`, `src/ir_codegen.rs`, `src/ir_aarch64.rs`, `src/ir_riscv64.rs`) con SSA completo `mem2reg_ssa` (`Phi`), `inline_ir_calls`, división constante `magic_u32`/`magic_i32`, GVN, TBAA, propagación de constantes/copias, strength reduction, DSE, CSE, DCE, LICM, `CRUSTY_IR_STATS=1`, emisión directa de código máquina x86-64 (`src/ir_x86_emit.rs` con vectorización AVX2 de 256 bits, sin paso por `.s`), GPR regalloc callee-saved (`nregs`), funciones hoja sin marco, eliminación TCO, `f32_round` y `alloca` en **los 7 destinos**; FP regalloc (`nfregs` y `fconst_save`) en los 6 destinos aplicables (excl. `i386` x87); `long double` de 80 bits (`f80`) en `x86_64` y `i386`; secciones `.bss`/`.rodata` con `.type`/`.size` (`%` en ARM32).
- **Toolchain**: ensamblador ELF integrado para los 7 destinos (incl. x86 VEX/EVEX en `src/asm/x86_vex.rs` y relocalizaciones GOT en AArch64), DWARF v4 completo (`.debug_info`, `.debug_abbrev`, `.debug_line`, `.debug_aranges`) + `.eh_frame` en **los 7 destinos** (`-g`), enlazador estático integrado con `--gc-sections` nativo (`-nostdlib`), `-fPIC` en los 7 destinos, `-shared` en x86-64, feature flags de Cargo para omitir destinos no usados, y flags del kernel Linux (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry`, `-r`, `-T`).
- **100% independiente de `libgcc`**: los helpers `__int128`, div/mod de 64 bits en i386, `u64->f64` en ARM, división `_Complex` y `_Decimal32/64/128` (`src/decimal_rt.rs`) son autónomos — cero dependencias de `libgcc` en tiempo de ejecución.

Consulta [docs/DETAILS.md](docs/DETAILS.md) para los detalles de ABI, preprocesador y limitaciones conocidas.

## Pruebas

- `cargo test --workspace --release`: 16 pruebas unitarias (15 en `crusty`, 1 en `crusty-cxx`).
- `bash tests/run_tests.sh`: 110 regresiones, 14 negativas, `-M`/`-MM`, `-shared`, ABI mixta, `-std=*`, 7 destinos de ensamblado, 3 enlaces freestanding y `-O0`/`-O2`.
- En `ppc64le`, la generación de objetos y ejecutables estáticos ELF64 ELFv2 se verifica con `readelf` (no hay `qemu-ppc64le` en el host).

## Licencia

ISC. Ver `LICENSE`.
