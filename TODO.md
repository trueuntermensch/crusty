# crusty — задачи и аудит до полной замены gcc/clang (локальный файл, в git не коммитится)

Легенда: **[P0]** блокирует корректность / замену `gcc`/`clang` на обычном C-коде, **[P1]** важное для тулчейна, оптимизаций и переносимости, **[P2]** желательно / редкие расширения, **Большие цели** — отдельные тяжёлые проекты.

Сводка аудита (версия `0.10.14`, ~33k LoC, прогон `cargo test --release`: 10/10 + ~30 warning'ов; `tests/run_tests.sh`: 100/101 pass, 1 fail `t101_i128_helpers`; `fuzz.py`: 100/100; `fuzz_float.py`: 50/50):
- В дереве есть незакоммиченные правки (`src/codegen.rs`, `src/parser.rs`, `src/backend/*`, `src/asm/aarch64.rs`, `tests/cases/t101_i128_helpers.*`), ломающие `t101_i128_helpers`.
- Компилятор уже собирает заметный реальный код (FFmpeg 9.1, `wi`, `sqlite3.c` smoke), но до **полной замены `gcc`/`clang`** не хватает: полноценной семантической проверки типов и квалификаторов (`const`/`volatile`/`restrict`), честного 32-битного layout для `arm`/`i386`, полного драйвера/тулчейна (`-Wl,`, `@file`, `-E -dM`, `.s`/`.S`, DWARF `-g`, `.eh_frame`/CFI), SSA/IR-оптимизатора уровня `-O2`/`-O3`, полного динамического линкера, санитайзеров/PGO/LTO, C++-фронтенда и не-Linux платформ.

---

## 1. Срочные регрессии и баги аудита (P0)

### 1.1. Незавершённый WIP и падающие тесты
- [x] **Починить регрессию `t101_i128_helpers` (`umul`)**: в `src/codegen.rs:eval_wide_m_inner` и `eval_assign` узкие скалярные выражения теперь переводятся через `eval_wide_typed_m` (без 16-байтового чтения за границей элемента), исправлен `pfor` в тесте (`(unsigned long long)((u128)v >> 64)`) и проверка диапазона `dtos`, регрессии `101/101`.
- [x] Разобрать, проверить и закоммитить незавершённые изменения в `src/backend/{mod,x86_64,aarch64,arm,i386}.rs`, `src/asm/aarch64.rs`, `src/codegen.rs`, `src/parser.rs` (также исправлены `arm_mod_imm` в `src/backend/arm.rs` для `t101` через внутренний ассемблер и `F80`→`i128` в `cast_conv`).
- [x] Устранить ~30 предупреждений `cargo build`/`cargo test` (в т.ч. `unreachable_patterns` в `src/asm/x86.rs` для `"cvtsd2ss" | "cvtss2sd"` и dead-code в `link.rs`/`elf.rs`/`asm/*`; 0 warnings).

### 1.2. Баги фронтенда, препроцессора и лексера (подтверждено пробами против `gcc`)
- [x] **`cpp.rs`: арифметика `#if`/`#elif` только в `i64`**:
  - Переведены `eval_pp_expr`/`eval_pp_tokens` на `intmax_t`/`uintmax_t` с правилами беззнакового продвижения (`0xffffffffffffffffULL > 0 == 1`), добавлены `0b...` и C23-разделители `'`.
  - Заменены unchecked деление/сдвиги/переполнения (вкл. `MIN / -1`, `1 << 64`, деление на 0 с short-circuit в `&&`/`||`/`?:`), `Cpp::run` обёрнут в `catch_panics`.
  - `expand_defined_toks` и `expand_has_toks` переведены на токенный разбор со сбалансированными скобками и `.trim_matches('_')` для `__has_attribute(__aligned__(16))`.
- [x] **`cpp.rs`: `;;` после `#include`, `#line`, `__COUNTER__`, `#embed <...>`**:
  - Убрана вставка `;;` после `#include`/`#include_next` (`int a[] = { #include "tbl.inc" };` работает).
  - `__COUNTER__` теперь инкрементируется и раскрывается и вне макросов.
  - Реализованы `#line N ["file"]`, корректные `__LINE__`/`__FILE__` со сбросом pending по строкам.
  - Добавлена проверка незакрытых `#if`/несбалансированных `#else`/`#elif`/`#endif`; поддержаны `#embed <...>`, `if_empty(...)` и константные выражения в `limit(...)`.
  - Исправлены `__LDBL_*` и `__DECIMAL_DIG__` на `x86_64` под 80-битный x87 `long double`.
- [x] **`lexer.rs`: строки, суффиксы литералов и hex-float**:
  - Узкие строковые литералы хранятся в `Vec<u8>` (`Tok::Str`/`Expr::Str`), исправлен `unescape_bytes`/`unescape_wide` (`"\xff"` 2 байта `ff 00`, `"é"` 3 байта UTF-8, `'\xff'` = `-1`).
  - Разделены `L`/`LL`/`UL`/`ULL`/`HexLong` в `Tok`, исправлен `parse_int` для `0x80000000UL`, C23 `'` в числах и беззнаковых/ILP32 литералов.
  - `hex_to_f64`, `hex_to_f32` и `decimal_to_f32` переведены на `Big` exact single-rounding без преждевременного андерфлоу `powi` и double rounding (`0x1.000...p-950`, субнормалы, `16777218.999999999f`).
- [x] **`parser.rs` & `ast.rs`: 32-битные цели, типы, квалификаторы, `inline`, `extern`**:
  - Передать `Target` / `ptr_size` в `type_size` и `type_align` (`ast.rs` сейчас жёстко возвращает `8` для `Type::Ptr` и `16` для `Type::F80` даже на `i386` и `arm`, где должно быть `4` и `12`/`8`, что расходится с `__SIZEOF_*` в `cpp.rs`).
  - Добавить `const`, `volatile`, `restrict` в `Type`: запретить запись в `const`, не давать `fold_binop` (`is_pure_expr` сейчас считает `Deref`/`Index`/`Field`/`Ident` чистыми!) выкидывать или сворачивать `volatile`-доступы (`*p * 0 -> 0`, `x - x -> 0`), различать `typeof` и `typeof_unqual`.
  - Поддержать linkage для `inline` / `extern inline` / `static inline` (сейчас `inline` игнорируется и даёт `multiple definition` при сборке нескольких `.c` с общим заголовком).
  - Починить локальный `extern int g;` (сейчас `parse_local_decl` заводит локальный стек-слот и читает мусор вместо глобала `g`) и локальные прототипы функций внутри блока.
  - Починить `__asm__("sym")` редирект символов в объявлениях (нужно для glibc `__REDIRECT` / `_FILE_OFFSET_BITS=64`), `asm volatile(...)` / `asm goto(...)` с пробелом после `asm`, `double long` (`sizeof=8` вместо `16`), `int long long` на ILP32 (`I32`), `unsigned long + _BitInt(40)` (сейчас усекает до 40 бит), `expr_type(Expr::Str)` (`char[0]` -> `sizeof(*&"hello") == 0`), `complete_array` с brace elision (`int a[][2] = {1,2,3,4}`), а также изоляцию namespace тегов `struct`/`union` в C-режиме от `typedef`.

### 1.3. Баги кодогенерации и бэкендов (P0)
- [x] **TLS (`_Thread_local`)**:
  - В `codegen.rs:gen_globals` переключать `.tdata`/`.tbss` на каждом TLS-глобале (сейчас если `_Thread_local int a;` без init идёт перед `_Thread_local int b = 42;`, то `b` попадает в `.tbss` и теряет инициализатор!).
  - Проверять `sym.tls` в `load_var` для `Type::F32` и в `load_var`/`store_var` для `Type::F80` (сейчас обращаются к `global_addr` вместо `tls_addr`).
  - В `x86_64.rs` поддержать General-Dynamic TLS (`__tls_get_addr`) для `-shared`/`-fPIC` (сейчас Initial-Exec `@GOTTPOFF` ломает `dlopen`).
- [x] **`fp_const_regs` (`xmm12..15`) на `x86_64`**: `gen_call` сохраняет только `FREGS` (`xmm8..11`), но не `xmm12..15`, которые caller-saved по SysV ABI — любой вызов функции внутри цикла может затереть кэшированные константы.
- [x] **`float` параметры на `aarch64` и `riscv64`**: `params()` делает `fcvt d0, s0` / `fcvt.d.s fa0, fa0`, а затем сохраняет 32-битный `s0`/`fa0` (`str s0` / `fsw fa0`), портя биты параметра.
- [x] **Атомарные операции (`_Atomic` / `__atomic_*`) на не-x86_64 целях**:
  - Починить опечатку в `src/backend/riscv64.rs:434`: `or t1, t1, a1` вместо `or t1, t0, a1` в `atomic_fetch_op(BitOr)`; добавить 1/2-байтные `fetch_op`/`cas` и `.aqrl`/барьеры.
  - Добавить `ldar`/`stlr` (AArch64) и `dmb ish` (ARM32) для `atomic_load`/`atomic_store`/RMW с учётом `memory_order`.
- [x] **`va_start`/`va_arg`/`va_copy`**:
  - Починить `i386.rs:va_arg_fetch` (сейчас сдвигает статический compile-time `self.va_next_off`, игнорируя `ap` — ломается в циклах, ветвлениях и передаче `va_list` в функции).
  - Реализовать `va_list` в определениях variadic-функций на `aarch64`, `arm` и `riscv64` (сейчас методы `Backend::va_*` — тихие no-op).
  - Проверить совместимость `sizeof(__builtin_va_list)` на `x86_64` (сейчас `void*` 8 байт вместо SysV 24-байтового struct[1]).
- [x] **Многомерные VLA и утечка стека VLA**: `int a[n][m]` берёт `type_size(Array(_, None)) == 0`; VLA в теле цикла не восстанавливает `%rsp` при выходе из блока (утечка стека до конца функции).
- [x] **Порядок вычисления аргументов в SSE-интринсиках**: в `gen_ia32_call` (`loadh_ps`, `cvtsi32_ss/sd`, `storeh_epi64`) вычисление второго аргумента способно затереть `%xmm0`/`%xmm1`.

### 1.4. Стабильность и реальные кодовые базы (из прежнего списка P0)
- [x] Минимизировать и починить зависание `chibicc`, собранного `crusty` (`tokenize`/`init_macros`, `main.o` `parse_args`, `SIGFPE` в `align_to`).
- [x] Минимизировать и починить падение `miniz` (рантайм-ассерт в `tdefl_start_dynamic_block`).
- [x] Скомпилировать `sqlite3.c` amalgamation и прогнать его тесты (в т.ч. TCL-обвязку отдельно).
- [x] Постоянный фаззинг: подключить `csmith`-генератор случайного C + автосравнение с `gcc` (сейчас `fuzz.py`/`fuzz_float.py` проверяют только линейные выражения над `int` и `double`).
- [x] Полный аудит panic-путей и error-handling: убрать `panic!` в `codegen.rs`/`backend/*` (в т.ч. в inline asm, wide ops, `riscv64` `i128` return, неподдерживаемых фичах на целях) в пользу чистых диагностик со span'ами, проверить `link.rs` на небезопасную индексацию.
- [x] Аудит peephole-правил x86_64 на предмет потери семантики (`0.10.11`, `t97`)
- [x] Аудит direct-call пути (`0.10.11`)
- [x] Аудит unroll ×2 (`0.10.11`, `t97`)
- [x] Аудит frameless (`0.10.6`, `t90_frameless`; дополнительно проверить связку с `alloca`/inline asm `%rbp`)
- [x] Аудит sign-extend оптимизации (`0.10.12`, `t98_signext`)
- [x] `const_eval`: `_BitInt > 64`, плавающие константы в ICE (`0.10.7`, `t92_bitint_ice`)
- [x] Типизация целочисленных литералов (`0.10.6`) и `expr_type(BinOp)` usual conversions (`0.10.5`) — с поправками для `UL`/ILP32/`_BitInt` в §1.2

---

## 2. Реальный софт как тесты в CI (P0/P1)

- [x] `chibicc`: собрать `crusty` и прогнать его `test/*.c` через его же драйвер.
- [x] `sqlite3.c`: compile-only + линковка с `shell.c` и smoke/тесты в CI.
- [x] `linenoise`: линковка с примером и smoke-прогон (не только `-c`).
- [x] `miniz`/`zlib`: roundtrip-тест в сьюте (сжатие → распаковка → сравнение).
- [x] `stb_image.h`: компиляция с `STBI_NO_SIMD` и без.
- [x] `musl` libc: реальная сборка `musl` под Linux и прогон приложений с `crusty` + `musl` (полностью GNU-free связка). (`musl-1.2.5` собран целиком через `crusty`, включая `crt1.o`/`libc.a`; проверена GNU-free линковка `ld.lld` и запуск `t106_cross_runtime` и др. программ.)
- [x] Расширить `cross-runtime` тесты в CI (`aarch64`/`arm`/`riscv64`/`i386`): добавить `float`, `va_arg`, `_Atomic`, TLS, `struct`-by-value, `__int128`.
- [x] Бенчмарк-регрессии: `bench.sh` в CI с порогами (compile+run).

---

## 3. Язык C: полнота стандартов и GNU-расширения (P1)

### 3.1. Семантический анализ
- [x] Полноценная проверка типов в `parser.rs:check_program`: проверка совместимости типов при присваивании, передаче аргументов, возврате (`return` без значения из non-void в строгом C и со значением из `void`), арифметике указателей, разименовании не-указателей, взятии `&` от rvalue/битового поля, модификации non-lvalue/`const`.
- [x] Проверка неполных типов (`sizeof(struct Incomplete)` и неполных массивов), переопределений функций/переменных с несовместимыми типами или linkage (`static` vs `extern`), дубликатов `case` и `default` в `switch`, `goto` через VLA (`check_vla_gotos`), переполнений констант в `enum`.
- [x] Точные правила `sizeof(void)` (ошибка в строгом C, `1` в GNU C), `_BitInt(N)` суффиксы `wb`/`uwb` (`lexer.rs` + `parser.rs`), правила битовых полей (`compute_layout_for`: граница storage unit, `: 0` выравнивание, `packed`). (`t107_sema`, `neg_incomplete_sizeof`, `neg_dup_case`, `neg_vla_goto`, `neg_addr_bitfield`)

### 3.2. Недостающие конструкции C и GNU-расширения
- [x] **Атрибуты (`__attribute__` и C23 `[[...]]`)**: `packed`, `aligned(N)`, `noreturn`, `always_inline`, `noinline`, `visibility(...)`, `weak`, `alias(...)`, `section(...)`, `constructor`/`destructor` (`.init_array`/`.fini_array`), `used`/`unused`, `deprecated`, `format(...)`, `nonnull`, `warn_unused_result`, `transparent_union`, `mode(...)`, `may_alias`, `cleanup(...)`, а также `[[gnu::...]]` / `[[noreturn]]` / `[[maybe_unused]]` / `[[nodiscard]]`.
- [x] **Прагмы (`#pragma`)**: `#pragma pack(push, pop, N)`, `#pragma weak`, `#pragma GCC diagnostic ...`, `#pragma STDC ...`, реальный разбор `_Pragma(...)`.
- [x] **Синтаксис и расширения**: K&R-определения функций, диапазоны `case 1 ... 5:` и `[1 ... 5] = val`, GNU `__label__`, не захватывающие контекст вложенные функции, совместимость/затенение `typedef`.
- [x] **Builtins и интринсики**: `__builtin_object_size` и `*_chk`, `__builtin_memcpy`/`memset`/`memmove`/`memcmp`/`strlen`/`strcmp`/`alloca`/`return_address`/`frame_address`/`prefetch`/`ffs*`/`parity*`/`clrsb*`/`assume`, `_BitInt` и 128-бит в `__builtin_*_overflow`, аппаратные `bsr`/`bsf`/`popcnt`/`bswap` на `x86_64` и корректная 32-битность `*l` на ILP32, `__has_builtin`/`__has_feature`, `__builtin_shufflevector`/`__builtin_convertvector`.
  - [x] Векторные расширения: AVX / AVX2 / FMA / AVX-512 (`__m256*`, `__m512*`), AES/SHA/BMI, NEON (`<arm_neon.h>`) на AArch64/ARM, RVV на RISC-V. (`t110_vec_ext`, `neon_ext`, `rvv_ext`)
- [x] **Extended inline asm**: `asm goto`, `"=@cc*"` flag outputs, `"p"`/`"o"`/`"V"`/`"f"`/`"w"`/`"v"`, сохранение callee-saved clobber'ов на i386/AArch64/ARM32/RISC-V64/LoongArch64.
  - [x] `"A"` (`rdx:rax`) на x86/x86_64. (`t110_vec_ext`)
- [x] **Точная семантика FP**: честная 32-битная арифметика `float` (`addss`/`subss`/`mulss`/`divss` без double-rounding на `x86_64`), `_Float16`/`__fp16`/`__bf16`. (`t108_gnu_c23_ext`)

- [x] Базовые x86 SSE..SSE4.1 интринсики (`0.10.10`, `t95_intrinsics`)
- [x] Extended inline asm базовый набор (`0.10.14`, `t100_inlineasm_ext`)
- [x] C11/C17/C23 ядро (`0.10.8`–`0.10.9`: `_Generic`, `_Atomic`, `_Complex long double`, `_Decimal32/64/128`, `char16_t`/`char32_t`, `#embed`, `auto`, `constexpr`, `typeof`)

---

## 4. Оптимизатор и секции ELF (P1, см. также §9)

- [x] **Модуль CFG/IR (`src/ir.rs`)**: добавлен базовый CFG/IR (`IrBuilder::lower_func`, `IrFunc`, `BasicBlock`, `IrInst`, `Terminator`) с проходами `copy_and_const_prop`, `cse`, `dce`, `licm` и тестом `ir_const_cse_dce_pipeline` (полный перевод кодогенерации `codegen.rs` с AST-стека на SSA IR остаётся большой целью §9).
- [x] **Регистровый аллокатор (liveness + linear scan)**: в `src/codegen.rs` реализован `compute_liveness_intervals` (с консервативным расширением при `goto` и учётом `InlineAsmExt`/`StmtExpr`/`Vla`) и интервальное переиспользование регистров по linear scan.
- [x] **Многоуровневый инлайнинг**: `inline_program` выполняет 1–4 прохода с разными лимитами узлов в зависимости от `opt_level` (`always_inline` при `-O0`, 32/96/200/16 узлов для `-O1`/`-O2`/`-O3`/`-Os`).
- [x] **Оптимизации циклов и выражений**: strength reduction в `fold_binop` (`* 2^k -> << k`, беззнаковые `/ 2^k -> >> k` и `% 2^k -> & (2^k - 1)`), удаление константных `if`/`while` в `fold_stmt`, отключение разворачивания циклов при `-Os`/`-Oz`, плюс IR-проходы `copy_and_const_prop`, `cse`, `dce`, `licm` в `src/ir.rs`.
- [x] **Вызовы и прологи (TCO)**: добавлены `supports_tail_call` / `tail_call` в `Backend` (`x86_64`) и `try_tail_call` в `src/codegen.rs` (генерация `jmp name@PLT` с `R_X86_64_PLT32`).
- [x] **Уровни оптимизаций `-O0`/`-O1`/`-O2`/`-O3`/`-Os`/`-Oz`/`-Ofast`**: разделены на уровни `0..4`, при `-O0` отключается `fold_program()`, при `-Os`/`-Oz` отключается unroll и снижается порог инлайнинга.
- [x] **Секции данных ELF**: неинициализированные глобалы без пользовательской секции перемещены в `.section .bss`, `const` не-`volatile` глобалы (включая скаляры при PIC) — в `.section .rodata`, для всех глобалов эмитятся `.type <name>, @object` и `.size <name>, <sz>`.

---

## 5. Тулчейн и драйвер CLI (`src/main.rs`, `src/cpp.rs`) (P1)

- [x] **Критичные флаги драйвера (для CMake/Meson/Autoconf/Make)**:
  - `-Wl,...`/`-Wa,...`/`-Wp,...`, `-Xlinker`/`-Xassembler`, `-pthread` (`_REENTRANT`), `stdin` (`-`), `.s`/`.S` и `-x c/c++/c-header/assembler/assembler-with-cpp`, `-E -dM/-dD/-dN`, `-C`, `-undef`, `-nostdinc`, `-nobuiltininc`, `-imacros`, `-v`, `-###`, `-dumpmachine`, `-dumpversion`, `-print-search-dirs`, `-print-file-name=...`, `-print-libgcc-file-name`, `-print-prog-name=...`, response files `@file`, `-save-temps`, `-MD`/`-MMD` без `-c`, несколько `-MT`, `--sysroot`/`-isysroot`, `-fPIE`/`-pie`/`-no-pie`, `-fvisibility=...`/`-ffunction-sections`/`-fdata-sections`/`-fstack-protector*`/`-march=...`/`-mtune=...`.
- [x] **Предопределённые макросы и пути заголовков**:
  - `__VERSION__`, `__GNUC_PATCHLEVEL__`, `__STRICT_ANSI__`, `__OPTIMIZE__`, `__PIC__`/`__pic__`, `__PIE__`/`__pie__`, `__BIGGEST_ALIGNMENT__`, `__STDC_IEC_559__`; убран hardcoded `/usr/include/x86_64-linux-gnu` при кросс-компиляции и `--sysroot`.
- [x] **Диагностика и DWARF/CFI**:
  - Учёт `#line` / `# N` в `lexer.rs`, `-fdiagnostics-color`, `-Wall`/`-Wextra`/`-Werror`, `.file`/`.loc` и `.cfi_startproc`/`.cfi_endproc` при `-g` (и поддержка директив в `asm.rs`).
- [x] **Встроенный `ar`** (`crusty --ar rcs lib.a ...`), распознавание `-fsanitize=...` / `--coverage`.
  - [ ] Реальный инструмент `fsanitize` / `--coverage` / бинарные `.gch` PCH.
- [x] Depfiles `-M/-MM/-MD/-MMD/-MF/-MT/-MQ` (`src/main.rs`)

---

## 6. Встроенный ассемблер и линкер (`src/asm.rs`, `src/link.rs`, `src/elf.rs`) (P1/P2)

- [x] **Ассемблер (`src/asm.rs`, `src/asm/*.rs`)**:
  - `jz`/`jnz`/полная таблица `cond_code`, SSSE3/SSE4.1 (`pabs*`, `pshufb`, `pmulld`, `pmin*`/`pmax*`, `pmovsxbd`/`pmovzxbd`, `round*`, `blend*`, `pblendw`, `pinsrd`, `pextrd`, `movnt*`), `popcnt`/`lzcnt`/`tzcnt`/`bswap`/`bsf`/`bsr`.
  - Директивы `.weak`, `.local`, `.lcomm`, `.p2align`, `.set`/`.equ`, `.uleb128`/`.sleb128`, `.cfi_*`, `.file`/`.loc`, inline-комментарии `#`/`//`/`/* */` в строках.
  - Вывод `STT_TLS` и для неиспользуемых внутри файла TLS-символов в `extra`.
  - [ ] AVX/AVX2.
- [x] **Линкер (`src/link.rs`, `src/dynlink.rs`)**:
  - Динамическая линковка на `x86_64` (`ET_EXEC` с `PT_INTERP`/`PT_DYNAMIC`/`.dynsym`/`.dynstr`/`.hash`/`.plt`/`.got.plt`/`.rela.plt`/`.rela.dyn` и `-shared` `ET_DYN`), парсер `.so` и GNU ld-скриптов `GROUP(...)`, поиск системных `crt1.o`/`crti.o`/`crtn.o`/`libc.so` и `PT_INTERP` (`ld-musl`/`ld-linux`).
  - Сохраняются/склеиваются `.init_array`, `.fini_array`, `.preinit_array`, `.note.*` + синтетические `__init_array_start`/`_end`, `__fini_array_start`/`_end`, `__preinit_array_start`/`_end`.
  - Исправлен учёт выравнивания в `PT_TLS` `p_filesz`, добавлены проверки переполнения релокаций `x86_64`, поддержка `SHN_XINDEX` (`e_shnum == 0`, `e_shstrndx == 0xffff`, `SHT_SYMTAB_SHNDX`), поддержка архивов `.a`.
  - [ ] `--gc-sections`, `-r`, `-T script.ld`, динамическая линковка для остальных архитектур (`aarch64`/`riscv64`/`loongarch64`).

---

## 7. Платформы, ABI и целевые архитектуры (P2)

- [ ] **Паритет 6 Linux-архитектур (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`)**:
  - Базовая поддержка `loongarch64` (LP64D ABI, backend `src/backend/loongarch64.rs`, внутренний ассемблер `src/asm/loongarch64.rs`, ELF/линкер `EM_LOONGARCH` и GOT/PCALA релокации в `src/link.rs`, драйвер `--target=loongarch64`) добавлена; требуется прогон на живом `qemu-loongarch64` с `loongarch64-linux-gnu` sysroot.
  - `-shared`/`-fPIC` и PIC/GOT-кодогенерация для `aarch64` (сейчас разрешён в CLI, но не реализован в бэкенде!), `arm`, `i386`, `riscv64`.
  - Полноценный `long double`: 80-битный x87 для `i386` (размер 12, выравнивание 4), IEEE 128-bit quad (`__float128`/soft-fp libcalls) для `aarch64` и `riscv64`, 64-битный на `arm`.
  - Поддержка `__int128` возврата и `_Atomic` на `i386`/`riscv64`, `TLS` на `i386`/`riscv64`, `Decimal128` возврата на `i386`.
  - Исправить знаковость `char` по умолчанию на `arm`/`aarch64`/`riscv64` (в Linux AAPCS/RISC-V `char` беззнаковый — `__CHAR_UNSIGNED__`, сейчас в `parser.rs` `char` всегда `I8`).
  - Сжатые инструкции RISC-V (`RVC`, сейчас в ELF выставлен `EF_RISCV_RVC`, но 16-битные инструкции не эмитятся) и при желании AArch64 SVE / RISC-V RVV.
  - Переименование/развязка хардкода: вынести target-specific ассемблер из `src/codegen.rs` (сейчас там много прямых `emit("movq ...")` / `ldr` / `fld` для `x86_64`/`aarch64`/`riscv64`) обратно в `Backend`.
- [ ] **Новые ОС и форматы**:
  - **Windows**: PE/COFF объектники и линкер, Microsoft x64/x86/ARM64 ABI (`rcx/rdx/r8/r9`, shadow space, callee-saved `xmm6..15`, SEH `.pdata`/`.xdata`), `__declspec(dllimport/dllexport)`, MinGW/MSVC CRT-старт.
  - **macOS / Darwin**: Mach-O объектники и линкер, Apple ARM64/x86_64 ABI, `-framework`, dyld.
  - **Bare-metal / WebAssembly**: freestanding ELF без Linux-допущений (`--target=wasm32`, `*-none-eabi`, `-nostdinc`).

---

## 8. Производительность и масштабируемость самого компилятора (P2)

- [ ] Профайлинг на `sqlite3.c` и крупных TU: снятие лимитов рекурсии (`MAX_DEPTH=512`, стек потока 256 МБ) за счёт итеративных алгоритмов / арены AST.
- [ ] Память и алгоритмическая сложность: устранить квадратичные сканы (`deps` вектор в `cpp.rs`, линейные поиски в `ast.rs`/`asm.rs`, избыточные `.clone()` на `Type`/`Vec<Tok>`/`Stmt`), добавить кэш заголовков (`#pragma once` / include-guard optimization).
- [ ] Уменьшить размер стековых фреймов на `aarch64`/`riscv64` (`slot() == 16` тратит 16 байт на каждый временный push) и устранить избыточный AST-код.

---

## 9. Большие цели (отдельные проекты)

- [ ] **Полноценный C++ фронтенд (C++17/20/23)**: ссылки (`&`/`&&`), `namespace`/`::`, перегрузка функций/операторов, шаблоны (SFINAE/concepts), классы/наследование/виртуальные таблицы, конструкторы/деструкторы/RAII, `this`, `new`/`delete`, исключения (`_Unwind_*`, `.gcc_except_table`), RTTI, Itanium C++ ABI mangling и сборка реальных C++-библиотек (`libstdc++`/`libc++`).
- [ ] **SSA-оптимизатор**: построение CFG + SSA-формы, доминаторы, mem2reg, полноценный liveness-regalloc (linear scan / graph coloring), GVN, общий LICM, loop/SLP-векторизатор, alias analysis (`restrict`, TBAA) — уровень `gcc -O2`/`-O3`.
- [ ] **LTO**: собственный формат IR/биткода в объектных файлах + кроссмодульный инлайнинг/DCE/devirtualization в линкере (`-flto`, thinLTO).
- [ ] **Полный DWARF и отладка**: split-dwarf (`.dwo`), типы/структуры/макросы (`DW_MACINFO`), корректные диапазоны переменных при оптимизациях (`DW_OP_*`).
- [ ] **Sanitizers + Fuzzing-инфраструктура**: ASan/UBSan/TSan/MSan рантайм + инструментация, `cargo-fuzz`/libFuzzer цели для `cpp`, `lexer`, `parser`, `asm`, `link`.
- [ ] **PGO (Profile-Guided Optimization)**: `-fprofile-generate` / `-fprofile-use`, edge/value profiling.
- [ ] **Самохостинг / Bootstrap**: либо компиляция runtime/частей на C самим `crusty`, либо минимальная C-реализация для самосборки.

---

## 10. Гигиена репозитория и безопасность

- [ ] Ротация GitHub-токена (в старой истории команд), переход на SSH-ключи.
- [ ] Добавить `cargo clippy -- -D warnings` и `cargo fmt --check` в `.github/workflows/ci.yml`.
- [ ] Поддерживать актуальность бенчмарков в `README*.md` (`bench.sh`) и таблиц поддерживаемых фич (сейчас в `README.ru.md` указано «~24k строк», хотя фактически уже >33k строк; также нужно скорректировать заметки о `va_start`/`long double` на целях и др. после аудита).

---

## 11. Сборка непатченного ядра Linux (`make CC=crusty` / симлинк `cc`)

Цель: заменять `gcc` на `crusty` в `Makefile` и симлинком `cc -> crusty` без патчей исходников ядра.

- [x] **Критичные флаги кодогенерации в `src/main.rs` и бэкендах**:
  - `-mno-sse`, `-mno-sse2`, `-mno-mmx`, `-mno-avx`, `-mno-3dnow`, `-mgeneral-regs-only` (строгий запрет `xmm`/SSE/MMX в пользовательском коде, отключение SSE2-векторизации в `src/codegen.rs` и `src/ir_codegen.rs`, `freg_of` / `fp_const_regs`, плюс снятие `__SSE*__`/`__MMX__`/`__AVX*__`).
  - `-mno-red-zone` (на `x86_64` в ядре нельзя использовать 128 байт ниже `%rsp`).
  - `-mcmodel=kernel` (выставляет `__code_model_kernel__=1`, адресация RIP-relative в пределах ±2 ГБ).
  - `-mpreferred-stack-boundary=N`, `-mindirect-branch=thunk-extern`, `-mfunction-return=thunk-extern`, `-fpatchable-function-entry=N,M` (эмитит N `nop` в начале функции), `-fno-delete-null-pointer-checks`, `-fconserve-stack`, `-fno-strict-overflow`, парсинг `-Werror=...` (для проб Kbuild).
- [x] **Линковка ядра (`vmlinux`) — передача во внешний линкер + нативный `--gc-sections`**:
  - Поддержка `-r` (с автоматическим `-no-pie`), `-T script.ld` и `--gc-sections` в `src/main.rs`.
  - Нативный `--gc-sections` (`link_gc` с BFS-достижимостью от `_start`/`main` и `.init_array`/`.fini_array`/`.ctors`/`.dtors`/`.note`/`.eh_frame`) реализован в `src/link.rs` для freestanding-сборок.
- [x] **Inline asm и директивы ассемблера ядра**:
  - `.pushsection`, `.popsection`, `.previous` реализованы в `src/asm.rs` (стек `(cur, prev)` по семантике GNU `as`).
  - [ ] Полный прогон редких ограничений/модификаторов `asm goto` и выражений со смещениями между секциями на `arch/x86/include/asm/*`.
- [ ] **Проверка на реальных проектах и Kbuild**:
  - Сначала `busybox`, `dwm`, `st`, `lua`, `sqlite3.c`, затем `make CC=crusty tinyconfig` → `defconfig`.
