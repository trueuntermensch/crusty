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

- `int`, `long`, `char`, `short`, `unsigned`, `float`, `double`, `void`, `enum`
- punteros, arrays multidimensionales, structs/unions con alineación y padding
  naturales, acceso `.`/`->`, typedefs, punteros a función
- globales y locales con inicializadores escalares, agregados (`{...}`),
  designados (`.x=`, `[i]=`) y de string, `char a[] = "s"`, prototipos,
  definiciones, llamadas variádicas (todos los destinos) y definiciones
  variádicas (`va_start`/`va_arg`/`va_end`/`va_copy` en x86-64/i386; ver Limitaciones), locales `static`
- arrays de punteros a función y declaradores abstractos
  (`void (**)(void)` en casts), atributos GNU entre el tipo y el declarador
- builtins GNU: `__builtin_offsetof`, `__builtin_expect`,
  `__builtin_constant_p`, `__builtin_unreachable`,
  `__builtin_types_compatible_p`, `__builtin_assume_aligned`
- `__FILE__`, `__LINE__`, `__DATE__`, `__TIME__`
- `if`/`else`, `while`, `do`/`while`, `for`, `switch`/`case`/`default`
  (con fallthrough), `break`, `continue`, `return`
- `?:`, coma, casts (incluidos punteros), `sizeof`, `_Alignof`
- aritmética, bitwise, lógica, comparación, asignación y asignación compuesta
- aritmética entera y de coma flotante, promoción mixta int/double
- argumentos y retorno de struct de cualquier tamaño: clasificación SysV por
  octetos (registros integer/SSE hasta 16 bytes; si todas sus partes no
  caben en los registros restantes, la estructura entera va a la pila;
  a partir de ahí, memoria; retorno >8 bytes mediante sret)
- llamadas directas a libc (declarar a mano, p. ej. `int printf(const char*, ...);`)
- `-shared`/`-fPIC` en x86-64 (direccionamiento de globales vía GOT; rechazado
  en ARM32/i386/RISC-V64);
  `-M`/`-MM` listan todas las cabeceras incluidas, `-MD`/`-MMD` las escriben
  en el `.d`, y se respetan `-MF`/`-MT`

C11/C23: `_Bool`/`bool` (normalización 0/1), `_Static_assert` (verificado),
`_Noreturn`, `_Thread_local`, `_Alignof`, `_Alignas`, `_Generic`, `_Atomic`,
`auto` (deducción de tipo C23), `constexpr` (inicialización constante, de solo
lectura), `typeof`, `nullptr`, `true`/`false`, `static_assert`, `[[...]]`,
`__attribute__`. C17 no necesita nada extra.

### Preprocesador

Preprocesador token-stream (no por líneas): tokeniza primero, así que una
invocación de macro de función puede cruzar líneas y `#define NAME (` difiere
de `#define NAME(` (la adyacencia se marca con un token `FuncParen`).

Soportado: line splicing y eliminación de comentarios; macros de objeto y de
función con recursión por hide-set, prescan de argumentos y adyacencia en
`#define`; `__VA_ARGS__`, `__VA_OPT__`, `NAME...` de GNU; `#` (stringize) y
`##` (paste, incluido `, ## __VA_ARGS__`); `#define`/`#undef`;
`#include` (comillas/ángulos/calculado) con `-I` y directorios del sistema;
`#if`/`#elif` con expresiones constantes enteras completas y `defined`;
`#ifdef`, `#ifndef`, `#elifdef`, `#elifndef`, `#else`, `#endif`; `#error`,
`#warning`, `#line`, `#pragma`/`_Pragma`; `#embed` con parámetros `prefix`/`suffix`/`limit`/`if` (`__has_embed`);
`__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`,
`__has_extension`, `__has_feature`, `__has_warning`; `__COUNTER__`.

Predefinidos: `__STDC__`, `__STDC_VERSION__` (202311L), `__STDC_HOSTED__`,
`__STDC_UTF_16__`/`__STDC_UTF_32__`, macros de tipo del objetivo
(`__SIZE_TYPE__`, `__PTRDIFF_TYPE__`, `__INT64_TYPE__`, …), macros de tamaño y
endianness, y `__linux__`/`__unix__`/`__ELF__` más el macro de arquitectura.

### No implementado / parcial

- bibliotecas PIC/shared en ARM32, i386 y RISC-V64 (relocalizaciones absolutas;
  esos ejecutables se enlazan con `-no-pie`)
- `_BitInt(N)` con N <= 128 está implementado (guardado en el entero más
  pequeño, truncado y extensión de signo a N bits al asignar, operar,
  convertir, cargar y en `++`/`--`); N > 128 se rechaza. La aritmética
  `__int128` se baja a rutinas libgcc (`__multi3`, `__divti3`, ...) en x86-64,
  AArch64, i386 y RISC-V64; en ARM32 el backend emite sus propias rutinas
  software (libgcc armhf no trae rutinas TI). Devolver `__int128` por valor no
  está soportado en i386/RISC-V64; los atómicos escalares no están soportados
  en i386
- `long double`: aritmética x87 real de 80 bits en x86-64 (datos `.tfloat`,
  temporales x87, paso por memoria según SysV); en AArch64/ARM32/i386/RISC-V64
  es `Type::F80` (`sizeof`=16/align=16) con aritmética en `double`
- `_Atomic`: operaciones escalares vía builtins `__atomic_*` (por eso funciona
  `<stdatomic.h>`; en i386, sin atómicos escalares). `_Thread_local`/`__thread`:
  modelo TLS real (initial-exec en x86-64, global-dynamic en AArch64/ARM32; sin
  soporte en i386/RISC-V64); la aritmética `float` se hace en `double` y se
  redondea al guardar
- `_Alignas(N)` se aplica a locales, globales, campos de struct y tipos struct
  (`struct _Alignas(N) S { ... }`); las direcciones de los objetos se alinean en
  el punto de acceso. `_Alignas(64)` en pila se alinea de verdad en x86-64
  (limitado en los demás destinos)
- bitfields: empaquetados con layout autoconsistente; los signed se
  extienden con signo; los inicializadores con llaves y designados empaquetan
  los bits correctamente
- las definiciones de funciones variádicas usan el `va_list` estándar de
  SysV x86-64 (estado de 24 bytes, register save area de 176 bytes) y el
  `va_list` de i386 (puntero a los argumentos en pila); `va_start`/`va_arg`
  dentro de tus propias funciones variádicas aún no está implementado en
  AArch64/ARM32/RISC-V64 (llamar a funciones variádicas de biblioteca como
  `printf` funciona en los cinco destinos). En RISC-V64 los argumentos FP
  variádicos se pasan por posición gp (bits en registros `a`/pila), como exige
  LP64D; los parámetros FP fijos usan registros `fa`
- C++ completo: solo hay una capa sintáctica (`class` → `struct`, especificadores
  de acceso ignorados, nombre de clase usable como tipo); sin referencias,
  `::`, namespaces, overloading, templates, `this`, `new`/`delete`, `std::`,
  excepciones ni name mangling
- En ARM32 e i386 `long` es de 32 bits (ILP32; RISC-V64 es LP64D); en ARM32
  los argumentos variádicos de coma flotante usan el ABI de pares de registros
  core.
- el enlazador integrado es solo para freestanding (estático, sin libc/crt ni
  enlazado dinámico); los programas hosted y los casos no soportados pasan al
  enlazador externo con un aviso
- asm inline: `asm` sin operandos y GNU extended asm con
  outputs/inputs/clobbers: constraints `r`/`l`/`q`/`x`/`y`/`m`/`i`/`n`/`g`,
  registros fijos x86 `a`/`b`/`c`/`d`/`S`/`D`, constraints de matching
  (`"0"`), operandos con nombre, modificadores (`%b %h %w %k %q %c %n %z`),
  `%=`, operandos/salidas de memoria y preservación de callee-saved con
  clobbers; `asm goto` se rechaza con error

## Benchmarks

Máquina: Intel Core i5-13400F, Artix Linux, gcc 16.2.1, clang 23.1.5,
binutils 2.47, Rust 1.100.1. `tests/bench_big.c` tiene 300 funciones / 333 líneas.
Reproducir: `sh bench.sh`.

### Velocidad de compilación

| Entrada | crusty | gcc -O0 | gcc -O2 | clang -O0 |
|---------|-----|---------|---------|-----------|
| `bench_big.c` (300 funciones) | **22 ms** | 104 ms | 676 ms | 34 ms |
| bucle entero (`quicktest.sh`) | **11 ms** | 20 ms | 22 ms | 30 ms |

### Runtime (mejor de 3)

| Benchmark | crusty | gcc -O0 | gcc -O2 | clang -O2 |
|-----------|-----|---------|---------|-----------|
| `fib(32)` recursivo | 10 ms | 13 ms | 3 ms | 6 ms |
| bucle entero, 1e8 iteraciones | 35 ms | 158 ms | 38 ms | 19 ms |
| bucle double, 2e7 iteraciones | 20 ms | 40 ms | 10 ms | 20 ms |

`crusty` compila rápido e iguala o supera a `gcc -O0` tanto en código entero
como en bucles de coma flotante (evaluación FP directa en registros xmm).
Los niveles `-O0`/`-O1`/`-O2` activan optimizaciones (plegado de constantes
y simplificaciones algebraicas en el parser, inserción de funciones
pequeñas, desenrollado de bucles ×2, llamadas directas en registros, LICM
para constantes FP y funciones hoja sin marco en `-O2`, el nivel
predeterminado); `gcc -O2` sigue ganando en código con muchas llamadas
como fib.

### Tamaño

| Build | Tamaño |
|-------|--------|
| binario del compilador (release) | ~2.5 MB |
| binario de `bench_big.c` | ~89 KB |

## Pruebas de corrección

`tests/run_tests.sh` ejecuta 106 programas de regresión (aritmética, control,
punteros, arrays, structs/unions, typedefs/punteros a función, globales,
preprocesador, C11/C23, llamadas variádicas, lista enlazada, ordenación/criba/
matriz, inicializadores, bitfields, `goto`, VLA, `long double`, TLS, asm
inline, `__int128`/`_BitInt(<=128)`, capa C++). También ejecuta 10 pruebas
negativas (el código inválido debe ser rechazado), ensambla la salida para
x86-64/AArch64/ARM32/LoongArch64 y enlaza un
programa freestanding con `as`+`ld`, `clang`+`ld.lld` y el enlazador integrado (sin libc, sin gcc),
además de 13 pruebas unitarias (`cargo test`).

- x86-64: 106/106 regresiones pasan y coinciden con `gcc`/`g++`.
- Fuzzing diferencial: 100/100 programas enteros aleatorios, 50/50 programas
  double (`tests/fuzz.py`, `tests/fuzz_float.py`) y `tests/fuzz_diff.py`
  (`-O0`/`-O2` contra `gcc`) coinciden con la salida de referencia.
- AArch64, ARM32, i386, RISC-V64 y LoongArch64: el CI compila y enlaza el subconjunto
  portable en `cross-runtime` (`qemu-user` para AArch64/ARM32/i386/RISC-V64; comprobación
  de objetos y freestanding para LoongArch64).
- Proyectos C reales verificados en x86-64: `chibicc` (`make test`), `sqlite3` (`sqlite3.c` + `shell.c`), `miniz`, `linenoise`, `stb_image.h` y `FFmpeg 9.1`.

Las sondas cubren inicializadores, bitfields, `goto`, VLA, locales `static`,
`long double`, `#embed`, `_BitInt`, literales compuestos, inicializadores
designados, arrays globales/strings, retorno de structs grandes, layout de
`_Alignas` y precisión de `float`.

### Compilación real: FFmpeg 9.1

Las siete bibliotecas estáticas (`libavutil`, `libavcodec`, `libavformat`,
`libavfilter`, `libavdevice`, `libswresample`, `libswscale`) se compilan con
`crusty`: 245 unidades de traducción, `make -j1` termina con código 0.

Un programa pequeño enlazado contra ellas abre un WAV, detecta el formato, lee
paquetes, encuentra y abre el decodificador `pcm_s16le` y decodifica todas las
muestras. Su salida coincide con la del mismo programa compilado con GCC: ambos
decodifican 4 fotogramas / 2000 muestras con sumas de control idénticas.

La herramienta `ffmpeg` también se compila: `make ffmpeg` enlaza `ffmpeg_g` y
la despoja. Con un WAV se comporta igual que la compilación con GCC: mismo
mapeo de flujos y metadatos (`Lavc63.24.100 pcm_s16le`), misma salida de
progreso (`time=00:00:00.25`, `out_time_us=250000`, `bitrate=N/A`) y los WAV
regenerados son idénticos byte a byte.

Limitaciones: la compilación usa `--disable-asm --disable-inline-asm
--disable-x86asm` y un shim `stdatomic.h` de un solo hilo, y en ejecución solo
se probó la ruta WAV/PCM (`pcm_s16le`, `anull`, `null` y `wav`).

### musl / libre de GNU

El binario del compilador es Rust y no necesita un compilador C de GNU. La
salida es ensamblador System V / AAPCS estándar: la prueba freestanding se
enlaza con `as`+`ld` o con el ensamblador integrado de clang + `ld.lld` y se
ejecuta sin libc. Para programas hosted sigue haciendo falta una biblioteca C
y un ensamblador/enlazador. `musl-1.2.5` se compila por completo con `crusty`
(`crt1.o`/`libc.a`), y los programas en C compilados con `crusty` se enlazan
contra `musl` usando `ld.lld` y se ejecutan sin herramientas ni bibliotecas GNU.

## Licencia

ISC. Ver `LICENSE`.
