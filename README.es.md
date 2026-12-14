> **Idiomas:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

# crusty — un compilador de C pequeño en Rust

`crusty` es un compilador de un subconjunto de C99 escrito en Rust (~10k líneas
con tres backends), con soporte parcial de C11/C17/C23 y un preprocesador
token-stream completo. Emite
ensamblador GNU para **x86-64**, **AArch64** y **ARM32**, y delega el
ensamblado/enlazado a la cadena de herramientas del sistema, lo que mantiene
al compilador pequeño y portable entre Linux/BSD.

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
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm
```

La compilación cruzada usa el driver habitual del destino
(`aarch64-linux-gnu-gcc`, `arm-linux-gnueabihf-gcc`) o cualquier `--linker`
que entienda el ensamblador emitido. `--target=arm` sigue AAPCS32 con `long`
de 32 bits. Prueba rápida: `./quicktest.sh`.

## Arquitectura

| Etapa | Archivo | Notas |
|-------|---------|-------|
| Preprocesador | `src/cpp.rs` | macros, condicionales e includes por líneas |
| Léxico | `src/lexer.rs` | tokenizador, escapes y concatenación de strings |
| Parser | `src/parser.rs` | descenso recursivo, tabla de símbolos, layout de struct |
| AST | `src/ast.rs` | tipos, expresiones, sentencias, tamaños/alineación |
| Codegen | `src/codegen.rs` | recorrido de AST independiente del destino |
| Backends | `src/backend/{x86_64,aarch64,arm}.rs` | selección de instrucciones, ABI, peepholes |
| Driver | `src/main.rs` | CLI, invoca ensamblador/enlazador |

Modelo de valores: el resultado queda en el acumulador (`%rax`, `x0`, o
`r0:r1`); `acc = derecha`, `segundo = izquierda`. Los temporales viven en la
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
  definiciones, llamadas y definiciones variádicas
  (`va_start`/`va_arg`/`va_end`/`va_copy`), locales `static`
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
- `-shared`/`-fPIC` en x86-64 (direccionamiento de globales vía GOT);
  `-M`/`-MM` listan todas las cabeceras incluidas, `-MD`/`-MMD` las escriben
  en el `.d`, y se respetan `-MF`/`-MT`

C11/C23: `_Bool`/`bool` (normalización 0/1), `_Static_assert` (verificado),
`_Noreturn`, `_Thread_local`, `_Alignof`, `_Alignas`, `_Generic`, `_Atomic`,
`constexpr`, `typeof`, `nullptr`, `true`/`false`, `static_assert`, `[[...]]`,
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
`#warning`, `#line`, `#pragma`/`_Pragma`; `#embed` (`__has_embed`);
`__has_include`, `__has_attribute`, `__has_c_attribute`, `__has_builtin`,
`__has_extension`, `__has_feature`, `__has_warning`; `__COUNTER__`.

Predefinidos: `__STDC__`, `__STDC_VERSION__` (202311L), `__STDC_HOSTED__`,
`__STDC_UTF_16__`/`__STDC_UTF_32__`, macros de tipo del objetivo
(`__SIZE_TYPE__`, `__PTRDIFF_TYPE__`, `__INT64_TYPE__`, …), macros de tamaño y
endianness, y `__linux__`/`__unix__`/`__ELF__` más el macro de arquitectura.

Falta: parámetros `prefix`/`suffix`/`limit` de `#embed`.

### No implementado / parcial

- `_BitInt(N)` con N <= 64 está implementado (guardado en el entero más
  pequeño, truncado y extensión de signo a N bits al asignar, operar,
  convertir, cargar y en `++`/`--`); con N > 64 se reduce a 64
- `long double`: aritmética x87 real de 80 bits en x86-64 (datos `.tfloat`,
  temporales x87, paso por memoria según SysV); en AArch64/ARM32 es
  `Type::F80` (`sizeof`=16/align=16) con aritmética en `double`
- semántica real de `_Atomic`/`_Thread_local`; la aritmética `float` se hace en
  `double` y se redondea al guardar
- `_Alignas(N)` se aplica a locales, globales y campos de struct; `_Alignas(64)`
  en pila se alinea de verdad en x86-64 (limitado en AArch64/ARM32);
  `_Alignas` a nivel de `struct` no se respeta
- bitfields: empaquetados con layout autoconsistente; los signed se
  extienden con signo; los inicializadores con llaves y designados empaquetan
  los bits correctamente
- las definiciones de funciones variádicas usan el `va_list` estándar de
  SysV x86-64 (estado de 24 bytes, register save area de 176 bytes); en
  AArch64/ARM32 se emite pero no se ha validado en ejecución
- C++ completo: solo hay una capa sintáctica (`class` → `struct`, especificadores
  de acceso ignorados, nombre de clase usable como tipo); sin referencias,
  `::`, namespaces, overloading, templates, `this`, `new`/`delete`, `std::`,
  excepciones ni name mangling
- En ARM32 `long` es de 32 bits; los argumentos variádicos de coma flotante
  usan el ABI de pares de registros core.

## Benchmarks

Máquina: Intel Core i5-13400F, Artix Linux, gcc 16.2.1, clang 23.1.5,
binutils 2.47, Rust 1.100.0. `tests/bench_big.c` tiene 300 funciones / 333 líneas.

### Velocidad de compilación

| Entrada | crusty | gcc -O0 | gcc -O2 | clang -O0 |
|---------|-----|---------|---------|-----------|
| `bench_big.c` (300 funciones) | **32 ms** | 123 ms | 635 ms | 56 ms |
| bucle entero (`quicktest.sh`) | **13 ms** | 24 ms | 30 ms | 34 ms |

### Runtime (mejor de 3)

| Benchmark | crusty | gcc -O0 | gcc -O2 | clang -O2 |
|-----------|-----|---------|---------|-----------|
| `fib(32)` recursivo | 14 ms | 13 ms | 5 ms | 10 ms |
| bucle entero, 1e8 iteraciones | 41 ms | 132 ms | 41 ms | 54 ms |
| bucle double, 2e7 iteraciones | 133 ms | 37 ms | 12 ms | 19 ms |

`crusty` compila rápido y compite con `gcc -O0` en código entero; los bucles FP
siguen siendo más lentos porque las operaciones `float`/`double` pasan por el
modelo de acumulador y no hay optimización FP nativa.

### Tamaño

| Build | Tamaño |
|-------|--------|
| binario del compilador (release) | ~1.5 MB |
| binario de `bench_big.c` | ~60 KB |

## Pruebas de corrección

`tests/run_tests.sh` ejecuta 77 programas de regresión (aritmética, control,
punteros, arrays, structs/unions, typedefs/punteros a función, globales,
preprocesador, C11/C23, llamadas variádicas, lista enlazada, ordenación/criba/
matriz, capa C++). También ejecuta 20 sondas de gaps conocidos (todas pasan ya),
2 pruebas negativas, ensambla la salida para las tres arquitecturas y enlaza un
programa freestanding con `as`+`ld` y `clang`+`ld.lld` (sin libc, sin gcc).

- x86-64: 77/77 regresiones pasan y coinciden con `gcc`/`g++`.
- Fuzzing diferencial: 100/100 programas enteros aleatorios y 50/50 programas
  double coinciden con `gcc -O0` (`tests/fuzz.py`, `tests/fuzz_float.py`).
- AArch64 y ARM32: los 77 tests compilan y `clang --target=...` acepta el
  ensamblador; no se pudo ejecutar en este entorno (sin qemu-user ni sysroot
  cruzado instalado).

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
y un ensamblador/enlazador. musl no estaba instalado ni se pudo descargar en
este entorno, así que no se verificó empíricamente; la ruta prevista es
`-I /ruta/a/musl/include` y enlazar con musl (p. ej. `musl-gcc`, o `ld` con
`crt1.o`/`libc.a` de musl).

## Licencia

ISC. Ver `LICENSE`.
