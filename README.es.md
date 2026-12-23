> **Idiomas:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

<div align="center">
  <img src="cool-logo.webp" alt="crusty logo" width="240" />
  <h1>crusty — un compilador de C pequeño en Rust</h1>
</div>

`crusty` es un compilador de C compacto escrito en Rust (~25k líneas
con seis backends) y un preprocesador token-stream completo. Emite
ensamblador GNU para **x86-64**, **AArch64**, **ARM32**, **i386**, **RISC-V64** y **LoongArch64**; ensambla
su propia salida con un ensamblador integrado (escribe objetos ELF directamente),
enlaza los programas freestanding con un enlazador integrado y delega el enlazado
hosted a la cadena de herramientas del sistema, lo que mantiene
al compilador pequeño y portable entre Linux/BSD.

## ¿por qué?

odio GNU. código heredado viejo que apenas funciona en tu máquina siempre es peor que algo nuevo y rápido.
en mi opinión gcc/clang son demasiado grandes y pesados.
cuanto menos código tenemos, menos vulnerabilidades hay y más rápido compilamos.
la seguridad de memoria, legibilidad del código, etc. también importan.
intentaré alcanzar el rendimiento de gcc con una base de código mucho más pequeña, aunque todavía falta para usarlo a diario.

## Resumen de rendimiento

Intel i5-13400F, `gcc 16.2.1`, `clang 23.1.7`, `crusty 0.10.14` (`-O2` por defecto). Reproducir con `sh bench.sh`.

| Benchmark | `crusty` (compilación / ejecución) | `gcc -O0` | `gcc -O2` | `clang -O0` | `clang -O2` |
|---|---:|---:|---:|---:|---:|
| **`fib`** (`tests/bench_fib.c`) | **12 ms** / **5 ms** | 19 ms / 14 ms | 44 ms / 3 ms | 29 ms / 22 ms | 33 ms / 8 ms |
| **`intloop`** | 27 ms / **21 ms** | 19 ms / 149 ms | 24 ms / 38 ms | 29 ms / 49 ms | 35 ms / 19 ms |
| **`fp`** (`tests/bench_fp.c`) | **12 ms** / **10 ms** | 21 ms / 39 ms | 23 ms / 10 ms | 42 ms / 38 ms | 33 ms / 20 ms |
| **`bench_big.c`** (300 funcs, `-S`) | **19 ms** | 104 ms | 650 ms | 33 ms | 419 ms |

Destacados: compilación **34.2× más rápida** que `gcc -O2` (`19 ms` vs `650 ms` en `bench_big.c`), **1.8× más rápido** que `gcc -O2` en `intloop`, **2× más rápido** que `clang -O2` en `fp` y **más rápido que `clang -O2` en `fib`** (`5 ms` vs `8 ms`).

## Compilación

```sh
cargo build --release
# binario: target/release/crusty
```

## Uso

```sh
crusty hello.c                     # -> hello.out (x86-64 por defecto)
crusty hello.c -o hello            # salida explícita
crusty hello.c -S                  # solo emitir ensamblador (hello.out.s)
crusty hello.c --keep-asm          # conservar el .s junto al ejecutable
crusty hello.c --parse-only        # solo front-end (comprobación de sintaxis)
crusty hello.c --linker=clang      # elegir el driver ensamblador/enlazador
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm | i386 | riscv64 | loongarch64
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
| Parser | `src/parser.rs` | descenso recursivo, tabla de símbolos, layout de struct |
| AST | `src/ast.rs` | tipos, expresiones, sentencias, tamaños/alineación |
| Codegen | `src/codegen.rs` | recorrido de AST independiente del destino |
| Backends | `src/backend/{x86_64,aarch64,arm,i386,riscv64,loongarch64}.rs` | selección de instrucciones, ABI, peepholes |
| Ensamblador | `src/asm.rs`, `src/asm/*.rs`, `src/elf.rs` | ensamblador integrado del subconjunto emitido por crusty; escritor de objetos ELF |
| Enlazador | `src/link.rs` | enlazador estático integrado para programas freestanding (`-nostdlib`); archivos `.a` bajo demanda |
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
- **Preprocesador**: token-stream completo (`#if`/`#elif`, `__VA_ARGS__`/`__VA_OPT__`, `#`/`##`, `#embed`, `#pragma once`, `__has_include`/`__has_attribute`/`__has_builtin`, `-M`/`-MM`/`-MD`/`-MMD`, `-E -dM`).
- **Extensiones**: builtins GNU (`__builtin_expect`, `__builtin_constant_p`, `__builtin_object_size`, `__builtin_offsetof`, etc.), asm inline extendido (incl. `.pushsection`/`.popsection`/`.previous`), intrínsecos x86 SSE/SSE2 y `vector_size`.
- **Optimizador y codegen**: pipeline CFG IR (`src/ir.rs`, `src/ir_codegen.rs`) con propagación de constantes/copias, CSE, DCE, LICM, asignador linear-scan, funciones hoja sin marco, shrink-wrapping, eliminación TCO / TRE binario, inlining con ramas y vectorización SSE2 de 4 vías; secciones `.bss`/`.rodata` con `.type @object`/`.size`.
- **Toolchain**: ensamblador ELF integrado para los 7 destinos, enlazador estático integrado con `--gc-sections` nativo (`-nostdlib`), `-shared`/`-fPIC` y `-g` en x86-64, y flags del kernel Linux (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry`, `-r`, `-T`).

Consulta [docs/DETAILS.md](docs/DETAILS.md) para los detalles de ABI, preprocesador y limitaciones conocidas.

## Pruebas

- `cargo test --release`: 14 pruebas unitarias (léxico, cpp, layout, IR).
- `bash tests/run_tests.sh`: 110 regresiones, 14 negativas, `-M`/`-MM`, `-shared`, ABI mixta, `-std=*`, 7 destinos de ensamblado, 3 enlaces freestanding y `-O0`/`-O2`.
- En `ppc64le`, la generación de objetos y ejecutables estáticos ELF64 ELFv2 se verifica con `readelf` (no hay `qemu-ppc64le` en el host).

## Licencia

ISC. Ver `LICENSE`.
