> **Языки:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

# crusty — маленький C-компилятор на Rust

`crusty` — компилятор сабсета C99 на Rust (~6k строк вместе с тремя бэкендами)
с частичной поддержкой C11/C17/C23 и полноценным token-stream препроцессором.
Выдаёт GNU-ассемблер для **x86-64**,
**AArch64** и **ARM32**, сборку/линковку делегирует системному тулчейну —
компилятор остаётся маленьким и переносимым на Linux/BSD.

## Сборка

```sh
cargo build --release
# бинарник: target/release/crusty
```

## Использование

```sh
crusty hello.c                     # -> hello.out (x86-64 по умолчанию)
crusty hello.c -o hello            # явный вывод
crusty hello.c -S                  # только ассемблер (hello.out.s)
crusty hello.c --keep-asm          # сохранить .s рядом с исполняемым
crusty hello.c --parse-only        # только фронтенд (проверка синтаксиса)
crusty hello.c --linker=clang      # выбор драйвера ассемблера/линкера
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm
```

Кросс-компиляция использует обычный драйвер цели (`aarch64-linux-gnu-gcc`,
`arm-linux-gnueabihf-gcc`) или любой `--linker`, понимающий выданный
ассемблер. `--target=arm` — AAPCS32, `long` 32-битный. Быстрый тест:
`./quicktest.sh`.

## Архитектура

| Этап | Файл | Заметки |
|-------|------|-------|
| Препроцессор | `src/preproc.rs` | макросы, условия и include по строкам |
| Лексер | `src/lexer.rs` | токенизатор, escapes и склейка строк |
| Парсер | `src/parser.rs` | рекурсивный спуск, таблица символов, layout struct |
| AST | `src/ast.rs` | типы, выражения, стейтменты, размеры/выравнивание |
| Codegen | `src/codegen.rs` | целезависимый обход AST |
| Бэкенды | `src/backend/{x86_64,aarch64,arm}.rs` | выбор инструкций, ABI, peephole |
| Driver | `src/main.rs` | CLI, запуск ассемблера/линкера |

Модель значений: результат в аккумуляторе (`%rax`, `x0`, `r0:r1`);
`acc = правое`, `second = левое`. Временные — на стеке. x86-64: мини
регистровый аллокатор (`r12`–`r15` для целых, `xmm8`–`xmm11` для `double`,
только в функциях с циклами, исключая `&x` и FP32) + peephole-проход
(слияние cmp+jcc, `push`/`pop`, `incq`, reduction `*2^n`, формы `x += e`,
чистка XMM). Полного регаллока нет, инлайнинга нет.

## Поддерживаемый сабсет

- `int`, `long`, `char`, `short`, `unsigned`, `float`, `double`, `void`, `enum`
- указатели, многомерные массивы, struct/union с естественным выравниванием и
  padding, доступ `.`/`->`, typedef, указатели на функции
- глобальные и локальные с скалярными, агрегатными (`{...}`),
  designated-инициализаторами (`.x=`, `[i]=`) и string-инициализаторами,
  `char a[] = "s"`, прототипы, определения функций, variadic-вызовы и
  определения (`va_start`/`va_arg`/`va_end`/`va_copy`), `static`-локальные
- массивы указателей на функции и абстрактные деклараторы
  (`void (**)(void)` в кастах), GNU-атрибуты между типом и декларатором
- GNU builtins: `__builtin_offsetof`, `__builtin_expect`,
  `__builtin_constant_p`, `__builtin_unreachable`,
  `__builtin_types_compatible_p`, `__builtin_assume_aligned`
- `__FILE__`, `__LINE__`, `__DATE__`, `__TIME__`
- `if`/`else`, `while`, `do`/`while`, `for`, `switch`/`case`/`default`
  (с fallthrough), `break`, `continue`, `return`
- `?:`, запятая, касты (включая указатели), `sizeof`, `_Alignof`
- арифметика, bitwise, логика, сравнения, присваивание и составные
- целочисленная и плавающая арифметика, смешанные промоции int/double
- аргументы struct; возврат struct любого размера (sret >8 байт)
- прямые вызовы libc (объявляйте сами: `int printf(const char*, ...);`)

C11/C23: `_Bool`/`bool` (нормализация 0/1), `_Static_assert` (проверяется),
`_Noreturn`, `_Thread_local`, `_Alignof`, `_Alignas`, `_Generic`, `_Atomic`,
`constexpr`, `typeof`, `nullptr`, `true`/`false`, `static_assert`, `[[...]]`,
`__attribute__`. C17 не требует дополнений.

### Препроцессор

Token-stream препроцессор (не строчный): сначала токенизация, поэтому вызов
function-like макроса может пересекать границы строк, а `#define NAME (` и
`#define NAME(` различаются (смежность отслеживается токеном `FuncParen`).

Поддерживается: line splicing и удаление комментариев; object-like и
function-like макросы с hide-set-рекурсией, prescan аргументов и
`#define`-смежностью; `__VA_ARGS__`, `__VA_OPT__`, GNU `NAME...`;
`#` (stringize) и `##` (paste, включая `, ## __VA_ARGS__`);
`#define`/`#undef`; `#include` (кавычки/уголки/вычисляемый) с `-I` и
системными каталогами; `#if`/`#elif` с полными целочисленными константными
выражениями и `defined`; `#ifdef`, `#ifndef`, `#elifdef`, `#elifndef`,
`#else`, `#endif`; `#error`, `#warning`, `#line`, `#pragma`/`_Pragma`;
`#embed` (`__has_embed`); `__has_include`, `__has_attribute`,
`__has_c_attribute`, `__has_builtin`, `__has_extension`, `__has_feature`,
`__has_warning`; `__COUNTER__`.

Предопределены: `__STDC__`, `__STDC_VERSION__` (202311L), `__STDC_HOSTED__`,
`__STDC_UTF_16__`/`__STDC_UTF_32__`, целевые type-макросы (`__SIZE_TYPE__`,
`__PTRDIFF_TYPE__`, `__INT64_TYPE__`, …), макросы размеров/порядка байтов,
`__linux__`/`__unix__`/`__ELF__` и макрос архитектуры.

Нет: параметров `prefix`/`suffix`/`limit` у `#embed`.

### Не реализовано / частично

- `_BitInt(N)` отображается на ближайшее целое, без усечения до N бит;
  `long double` — `Type::F80` (`sizeof`=16/align=16, арифметика в `double`)
- реальная семантика `_Atomic`/`_Thread_local`; арифметика `float`
  выполняется в `double` и округляется при записи
- `_Alignas(N)` применяется к локальным, глобальным и полям struct;
  `_Alignas(64)` на стеке реально выравнивает на x86-64 (на AArch64/ARM32 —
  ограниченно); struct-level `_Alignas` перед `struct` не учитывается
- bitfields: packed, самосогласованный layout; signed расширяются со знаком;
  bitfields в brace-инициализаторах не гарантированы
- передача struct больше 8 байт **по значению** аргументом
  (возвращайте его или передавайте указатель)
- определения variadic-функций используют стандартный SysV x86-64 `va_list`
  (24-байтовое состояние, 176-байтовая register save area); для
  AArch64/ARM32 `va_list` генерируется, но рантайм не проверен
- полноценный C++: есть только синтаксический слой (`class` → `struct`,
  спецификаторы доступа игнорируются, имя класса можно использовать как тип);
  нет ссылок, `::`, namespace, overloading, шаблонов, `this`, `new`/`delete`,
  `std::`, исключений и name mangling
- На ARM32 `long` 32-битный; variadic FP-аргументы используют ABI пар
  core-регистров.

## Бенчмарки

Машина: Intel Core i5-13400F, Artix Linux, gcc 16.2.1, clang 23.1.5,
binutils 2.47, Rust 1.100.0. `tmp/bench_big.c` — 300 функций / 333 строки.

### Скорость компиляции

| Вход | crusty | gcc -O0 | gcc -O2 | clang -O0 |
|------|-----|---------|---------|-----------|
| `bench_big.c` (300 функций) | **32 мс** | 123 мс | 635 мс | 56 мс |
| целый цикл (`quicktest.sh`) | **13 мс** | 24 мс | 30 мс | 34 мс |

### Runtime (лучшее из 3)

| Бенчмарк | crusty | gcc -O0 | gcc -O2 | clang -O2 |
|-----------|-----|---------|---------|-----------|
| `fib(32)` рекурсия | 14 мс | 13 мс | 5 мс | 10 мс |
| целый цикл, 1e8 итераций | 41 мс | 132 мс | 41 мс | 54 мс |
| цикл double, 2e7 итераций | 133 мс | 37 мс | 12 мс | 19 мс |

`crusty` быстро компилирует и не уступает `gcc -O0` на целочисленном коде;
FP-циклы медленнее: операции `float`/`double` идут через модель аккумулятора,
нативной FP-оптимизации нет.

### Размер

| Сборка | Размер |
|-------|--------|
| бинарник компилятора (release) | ~1.0 МБ |
| бинарник `bench_big.c` | ~60 КБ |

## Тесты корректности

`tmp/run_tests.sh` запускает 30 регрессионных программ (арифметика,
управление, указатели, массивы, struct/union, typedef/указатели на функции,
глобальные, препроцессор, C11/C23, variadic, связный список,
сортировка/решето/матрица, слой C++). Также 20 проб известных пробелов (все
теперь проходят), 2 негативных теста, ассемблирование для трёх архитектур и
линковку freestanding-программы через `as`+`ld` и `clang`+`ld.lld` (без libc
и без gcc).

- x86-64: 30/30 регрессий проходят и совпадают с эталоном `gcc`/`g++`.
- Дифференциальный фаззинг: 100/100 случайных целочисленных программ и
  50/50 программ с double совпадают с `gcc -O0` (`tmp/fuzz.py`,
  `tmp/fuzz_float.py`).
- AArch64 и ARM32: все 30 тестов компилируются, `clang --target=...`
  принимает ассемблер; запуск в этом окружении невозможен (нет qemu-user и
  кросс-sysroot).

Пробы покрывают инициализаторы, bitfields, `goto`, VLA, `static`-локальные,
`long double`, `#embed`, `_BitInt`, compound literals, designated-инициализаторы,
глобальные массивы/строки, возврат больших struct, layout `_Alignas` и
точность `float`.

### Реальная сборка: `wi`

`crusty` собирает читалку Wikipedia `wi` (`wi.c`, libcurl + POSIX.1-2008) с
системными заголовками glibc:

```sh
cd tmp/wi
/home/darling/crusty/target/release/crusty wi.c -o wi-crusty -lcurl
```

`-v`, `-h`, без аргументов, `-z`, `-q`, `-i`, `-w 40`, `-l en|de` и живой
сетевой запрос `-l en London` дают побайтово тот же вывод и коды возврата, что
и эталон `cc -O2`. По пути исправлены, среди прочего: ширина `long int`/
`size_t`, `extern`-объявления (без локального хранилища для
`stdin`/`stdout`/`stderr`), decay массивов-параметров (`char *argv[]`),
инициализация строковых членов struct и общий тип тернарного оператора.

### Реальная сборка: FFmpeg 9.1

Все семь статических библиотек FFmpeg 9.1 собираются `crusty` на x86-64:

```
libavutil.a  libavcodec.a  libavformat.a  libavfilter.a
libavdevice.a  libswresample.a  libswscale.a
```

245 единиц трансляции, `make -j1` завершается с кодом 0. Слинкованная с ними
программа работает:

```sh
crusty -I build -I ffmpeg-9.1 demo.c \
  -Lbuild/libavformat ... -lavformat -lavcodec -lavfilter \
  -lswscale -lswresample -lavutil -lm -o demo && ./demo
```

В рантайме проверен полный путь демуксинга и декодирования:
`avformat_open_input` (auto-detect и явный `wav`), `avformat_find_stream_info`,
`av_read_frame` (4 пакета / 4000 байт сэмпла), `avcodec_find_decoder` +
`avcodec_open2` для `pcm_s16le`, `avcodec_send_packet`/`avcodec_receive_frame`
(4 кадра, 2000 сэмплов). Также проверены `av_log`, `av_strerror`, `av_fifo_*`,
`av_dict_*`, `av_strdup`, `avio_*`, probe-API и функции версий. Configure
запускается с `--disable-asm --disable-inline-asm --disable-x86asm
--disable-pthreads --disable-everything`; CLI-программы не собираются. Для
этого потребовались `-P` в драйвере (проверки FFmpeg `test_cpp`), typedef-ы
функций в скобках, объединение tentative-определений, `__func__`, корректный
`.globl` для нестатических данных, 16-байтовое выравнивание стека при
косвенных вызовах, `sizeof` для forward-объявленных структур и упаковка
инициализаторов bitfield.

### musl / GNU-free

Бинарник компилятора — Rust, GNU C-компилятор не нужен. Выход — стандартный
System V / AAPCS ассемблер: freestanding-тест линкуется обычными `as`+`ld`
или встроенным ассемблером clang + `ld.lld` и запускается без libc. Для
hosted-программ всё равно нужны C-библиотека и ассемблер/линкер. musl в этом
окружении не установлен и не скачался, поэтому сборку под musl эмпирически
проверить не удалось; предполагаемый путь — `-I /path/to/musl/include` и
линковка с musl (например, `musl-gcc` либо `ld` с `crt1.o`/`libc.a` от musl).

## Лицензия

MIT. См. `LICENSE`.
