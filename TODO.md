# crusty — открытые задачи

> Версия `0.11.5`, **~59k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) — все 7 на полном паритете по `Backend`-методам (`YES`/`NP`, 0 пропусков).
> Все выполненные пункты убраны; ниже только реально открытые задачи.

Легенда: **[P1]** важное для корректности, тулчейна и оптимизаций, **[P2]** желательно / редкие расширения, **Большие цели** — отдельные крупные проекты.

---

## 1. Баги, предупреждения и безопасность (P1)

- [x] **Починить 4 warning'а в `src/parser.rs`** (и оставшиеся warning'и в `src/ir_riscv64.rs` — `cargo build --release` собирается с **0** предупреждений).
- [ ] **Убрать оставшиеся `panic!`/`unreachable!` и `.unwrap()`/`.expect()` в `src/`**:
  - Заменить паники на неподдерживаемых редких путях (например, `Decimal128` return на `i386`, неподдерживаемый `complex` elem type) на нормальные диагностики с `file:line:col`.
- [ ] **Стандартный синтаксис TLS для внешнего `clang`/GNU `as`**:
  - На `aarch64` и `arm` сейчас эмитятся внутренние релокации `:tls_gd:`/`:tls_gd_lo12:` и `:tls_gd_lo16:`/`:tls_gd_hi16:`, которые принимает встроенный ассемблер `crusty`, но отклоняет `clang`.
- [x] **Полная независимость от `libgcc` для `_Decimal32/64/128`**:
  - Добавлен встроенный лениво-инъектируемый рантайм `src/decimal_rt.rs` (`__crusty_bid_*`); `__int128`, i386 64-bit `div`/`mod`, ARM `u64->f64`, `_Complex` division и `_Decimal32/64/128` полностью независимы от `libgcc`.

---

## 2. Платформы, ABI и расширения (P1/P2)

- [ ] **Динамический линкер (`src/dynlink.rs`) и `-shared` для не-`x86_64` целей**:
  - Сейчас в `dynlink.rs` захардкожены `Target::X86_64` и `EM_X86_64 = 62`; расширить на `aarch64`, `riscv64`, `loongarch64`, `ppc64le`, `arm`, `i386`.
- [ ] **Знаковость `char` по умолчанию**:
  - На `arm`/`aarch64`/`riscv64`/`ppc64le` по Linux ABI `char` беззнаковый (`__CHAR_UNSIGNED__`); сейчас в `parser.rs` `char` всегда `I8`.
- [ ] **Полноценный 128-битный `long double` (IEEE binary128)** на `aarch64`, `riscv64`, `loongarch64`, `ppc64le` (сейчас `double`; на `x86_64` и `i386` уже настоящий 80-битный x87 `f80`).
- [ ] **Расширения ассемблера x86 (`src/asm/x86_vex.rs`)**:
  - Сжатый `disp8*N` в EVEX, broadcast `{1toN}`, rounding `{rn-sae}`/`{sae}`, редкие инструкции AVX-512 (VNNI/BF16/FP16).
- [ ] **Сжатые инструкции RISC-V (`RVC`)**, AArch64 SVE / RISC-V RVV, живой прогон `loongarch64` и `ppc64le` под `qemu-*`.
- [ ] **Другие ОС и форматы**:
  - **Windows**: PE/COFF, Microsoft x64/x86/ARM64 ABI, SEH, `__declspec(dllimport/dllexport)`.
  - **macOS / Darwin**: Mach-O, Apple ARM64/x86_64 ABI, dyld.
  - **Bare-metal / WebAssembly**: freestanding `--target=wasm32`, `*-none-eabi`.

---

## 3. Архитектурный рефакторинг и производительность (P1/P2)

- [ ] **Разбить монолит `src/parser.rs` (~10.6k LoC)** на подмодули (`types`, `expr`, `stmt`, `decl`, `sema`, `intrinsics`, `inline_asm`, `attr`).
- [ ] **Разбить монолит `src/codegen.rs` (~8.8k LoC)** и вынести target-specific `emit(...)` / проверки `Target::` обратно в `Backend`.
- [ ] **Снизить аллокации и `.clone()`** (interning типов / арена AST), убрать лимиты рекурсии (`MAX_DEPTH=512`, стек потока 256 МБ) на крупных TU (`sqlite3.c`, ядро Linux).
- [ ] **Оптимизация памяти и фреймов**: квадратичные сканы в `cpp.rs`/`ast.rs`/`asm.rs`, кэш заголовков (include-guard), уменьшить `slot() == 16` на `aarch64`/`riscv64`.

---

## 4. Оптимизатор, тулчейн и ядро Linux (P1)

- [ ] **Расширить IR-пайплайн (`src/ir.rs`, `src/ir_codegen.rs`)**:
  - Расширить покрытие `try_lower_func`, выделить target-independent интерфейс и добавить бэкенды IR для `aarch64` / `riscv64` / остальных целей (сейчас `ir_codegen.rs` — только `x86_64`).
- [ ] **Инструментация и PCH**: реальная реализация `-fsanitize=...`, `--coverage`, бинарные `.gch` PCH.
- [ ] **Ядро Linux v6.12 (`make CC=crusty`)**:
  - Доводка `.S` препроцессинга, редких модификаторов `asm goto` и оставшихся подсистем ядра до полной сборки `vmlinux`.
  - Прогон реальных проектов: `busybox`, `dwm`, `st`, `lua`, `tinyconfig` → `defconfig`.

---

## 5. CI и гигиена репозитория (P1)

- [ ] **Усилить `.github/workflows/ci.yml`**:
  - Добавить `cargo clippy --all-targets -- -D warnings` и `cargo fmt --check`.
  - Убрать `|| true` на проверке линковки `loongarch64`.
  - Добавить проверку сборки/объектника `ppc64le` и прогон `--no-default-features --features <target>`.
- [ ] **Гигиена и безопасность**:
  - Ротация GitHub-токена (в старой истории), переход на SSH-ключи; удалить локальный `push_token.md` (в `.gitignore`).
  - Почистить `tmp/` (**1.9 ГБ**), сжать `cool-logo.webp` (**999 КБ**).
  - Актуализировать `docs/DETAILS.md` под `0.11.5` (`README.md`, `README.ru.md`, `README.es.md` уже обновлены под реальные бенчмарки и `libgcc`-независимость).

---

## 6. Большие цели (отдельные проекты)

- [ ] **Полноценный C++ фронтенд (C++17/20/23)**: ссылки, `namespace`, перегрузка, шаблоны, классы/vtable, RAII, исключения, RTTI, Itanium ABI mangling.
- [ ] **SSA-оптимизатор**: CFG + SSA, доминаторы, mem2reg, graph coloring / linear scan regalloc, GVN, общий LICM, loop/SLP-векторизатор, TBAA (`gcc -O2`/`-O3`).
- [ ] **LTO** (`-flto`, thinLTO), **Sanitizers** (ASan/UBSan/TSan/MSan) + `cargo-fuzz`, **PGO**, **самохостинг / Bootstrap**.
  *(DWARF v4 `.debug_info`/`.debug_abbrev`/`.debug_line`/`.debug_aranges` с типами/функциями/переменными/`DW_OP_*` и `.eh_frame` для всех 7 целей уже реализованы.)*

---

## 7. Дорожная карта: обогнать `gcc` по скорости компиляции и исполнения

Принцип (как у QBE / Cranelift / Zig): **не** копировать 50+ тяжёлых проходов `gcc`, а сделать **один компактный SSA IR**, **3–4 быстрых слитых прохода** и **прямую эмиссию байтов без текстового `.s` round-trip**. Цель: **85–95% скорости `gcc -O2`** (и быстрее на числовых циклах) при **< 5% времени компиляции `gcc`**.

### Фаза 1 — Расширить покрытие IR (`src/ir.rs`, `src/ir_codegen.rs`, `src/codegen.rs`) [макс. ROI]
- [x] **Убрать частые откаты `IrBuilder::try_lower_func -> None` на AST-стековую машину**:
  - Поддержаны указатели и арифметика указателей (`LoadPtr`/`StorePtr`), массивы/индексация, поля `struct`/`union`, `switch`, `short-circuit` `&&`/`||`, тернарный `?:`, узкие типы `I8/U8/I16/U16`, `Expr::StmtExpr`.
  - Добавлен диагностический env `CRUSTY_IR_STATS=1` (`try_lower_func_with_reason`).
- [ ] **Разделить `src/ir_codegen.rs` на target-independent часть и lowering по целям**:
  - [x] Добавлены IR-бэкенды `aarch64` (`src/ir_aarch64.rs`) и `riscv64` (`src/ir_riscv64.rs`).
  - [ ] Добавить `loongarch64`, `ppc64le`, `arm`, `i386`.

### Фаза 2 — Настоящая SSA + быстрые проходы оптимизатора (`src/ir.rs`)
- [~] **SSA + `mem2reg` + SROA**:
  - [x] Добавлены `mem2reg_ssa` (dominance frontiers + `IrOp::Phi` + `eliminate_phis` с критическими рёбрами и `reorder_blocks_rpo`), `mem2reg_local` (вкл. TBAA store-to-load forwarding для `StorePtr`/`LoadPtr`), `dse`, `strength_reduce` (`* 2^k`, unsigned `/ 2^k`, `% 2^k`, **Granlund–Montgomery `magic_u32`/`magic_i32`** для деления/остатка на произвольную 32-битную константу), `prune_unreachable_blocks`, глобальное SSA-распространение констант.
  - [x] Расширено покрытие `IrBuilder::try_lower_func` на `goto`/`label`, `sizeof`, локальные `const`-переменные и указатели на поля-массивы.
  - [ ] Добавить **SROA** для полей локальных структур и дотянуть `try_lower_func` на функции с локальными массивами/структурами и `float` (главная причина оставшегося отставания в `sqlite3`/`miniz`/`stb_image`).
- [x] **Слитые проходы (в `optimize_ir`)**:
  1. `copy_and_const_prop` + `folding` + `strength_reduce` (вкл. `magic_u32`/`magic_i32`).
  2. `gvn` + `licm` (вынос инвариантных вычислений и `load` из циклов).
  3. `dce` + `dse` (удаление мёртвых вычислений и перезаписываемых `store`).
  4. Базовый **alias analysis** (`tbaa_may_alias`) для безопасного `licm`.
- [~] **Регистровый аллокатор** (`src/ir_x86_emit.rs`, `src/ir_codegen.rs`):
  - [x] В `ir_x86_emit.rs` реализованы linear scan с продлением жизни через backedge циклов и `copy_hints` coalescing (`Phi`/`Copy`).
  - [ ] Добавить live-range splitting и передачу/использование caller-saved регистров с live-across-call анализом.
- [~] **Instruction selection, peepholes и инлайнинг**:
  - [x] Реализованы IR-уровневый инлайнинг (`inline_ir_calls`), `imul_rri` и прямая запись в `dst_reg` (`ir_x86_emit.rs`).
  - [ ] Свёртка сложных addressing modes (`[base + idx*scale + disp]`), замена коротких `if (c) x = a; else x = b;` на `cmov`/`csel`.

### Фаза 3 — Автовекторизация и ускорение исполнения циклов
- [ ] **Общая векторизация простых циклов (loop + SLP)** вместо 2 захардкоженных SSE2-паттернов:
  - Определение unit-stride массивов без aliasing (runtime alias check или `restrict`), редукции (`+`, `min`, `max`, `^`), unroll ×4 с scalar epilogue.
  - Кодогенерация под **SSE2 / AVX2 / AVX-512** (используя готовый `src/asm/x86_vex.rs`), затем **NEON** (`aarch64`/`arm`) и **RVV** (`riscv64`).
- [ ] **LTO и PGO (позже)**:
  - Сериализация компактного IR в секцию `.crusty.ir` объектного файла для кроссмодульного инлайнинга/DCE (`-flto`).
  - Edge/value profiling (`-fprofile-generate` / `-fprofile-use`) для раскладки горячих веток и порогов инлайнинга.

### Фаза 4 — Ускорение самой компиляции (ещё ×3–5 на больших TU)
- [~] **Убрать текстовый round-trip через `.s`**:
  - [x] Реализована прямая эмиссия машинного кода `x86_64` в `DirectChunk` (`src/ir_x86_emit.rs` + `Asm::emit_chunk` + `CodeGen::finish_elf`), перенесены `LocalAlias`, linear-scan с backedge-продлением, `copy_hints` coalescing, `imul_rri`, прямая запись в `dst_reg` и прямая **256-битная AVX2**-векторизация циклов суммирования `i32` (`try_emit_avx2_i32_sum`).
  - [ ] Распространить AVX2-векторизацию на общий loop/SLP-векторизатор в `src/ir_x86_emit.rs` и перенести прямой эмиттер на `aarch64` и остальные цели.
- [ ] **Память и аллокации фронтенда (`src/ast.rs`, `src/parser.rs`, `src/codegen.rs`)**:
  - Ввести **type interning (`TypeId(u32)`)** вместо повсеместного `.clone()` на `Type` (сейчас >1 000 `.clone()` в `src/`).
  - Перевести AST на bump/arena-аллокатор (снижает фрагментацию и ускоряет очистку памяти после каждого TU).
- [~] **Препроцессор (`src/cpp.rs`)**:
  - [x] Добавлены **`guard_cache` (include-guard / `#pragma once` fast-path до чтения файла и лексинга)** и `deps_set` (O(1) дедупликация зависимостей).
  - [ ] Заменить оставшиеся линейные сканы макросов/тегов на `HashMap`/индексы.
- [ ] **Параллельная компиляция**:
  - Распараллелить обработку независимых `.c` файлов в `src/main.rs` (и опционально кодогенерацию независимых функций в одном TU).
- [ ] **Критерии приёмки (бенчмарки)**:
  - Прогонять `bench.sh` + `sqlite3.c` compile time после каждой фазы; фиксировать цифры (compile ms / execute ms) vs `gcc -O2` и `clang -O2`.

---

## 8. Чего не хватает для полной 1:1 замены `gcc`

Часть пунктов пересекается с разделами 1–7 выше; здесь собрана полная картина разницы между «хорошим C-компилятором» и **drop-in заменой системного `gcc`**:

### A. Драйвер и тулчейн (без делегирования системному `gcc`/`ld`)
- [ ] **Полная собственная hosted-линковка (без `cc`/`gcc` как линкера)**: сейчас `src/link.rs` работает для `-nostdlib`/freestanding, `src/dynlink.rs` — только `x86_64`, а обычная hosted-линковка с glibc (`crt1.o`/`crti.o`/`crtn.o`, `-lc`, `-lm`, `-lpthread`, `.so`, versioned symbols, `--as-needed`, `-Wl,...`) делегируется внешнему `linker_bin` (`gcc`/`clang`).
- [ ] **Собственный `crt*` для hosted-режима**: сам компилятор уже **100% независим от `libgcc`** (включая `_Decimal32/64/128` через `src/decimal_rt.rs`); для полного отказа от `gcc` при hosted-линковке не хватает собственных `crt1.o`/`crti.o`/`crtn.o` (или их генерации).
- [ ] **Динамический линкер (`src/dynlink.rs`) и `-shared` для всех 7 целей**: сейчас захардкожен `x86_64`.
- [ ] **Реальные флаги компиляции вместо заглушек в `src/main.rs`**: сейчас часть `-W*`, `-f*` (`-fstrict-aliasing`, `-fomit-frame-pointer`, `-fwrapv`, `-fvisibility=hidden` по умолчанию), `-m*` (`-march=native`, `-mavx2`), `-fsanitize=*`, `--coverage`, `-flto`, `.gch` PCH принимаются для совместимости с Makefile, но не все реально меняют кодогенерацию/диагностики.
- [ ] **Добить встроенный x86-ассемблер и TLS для внешнего `as`**: `pinsrw`/`pextrw` уже добавлены (`stbi_simd` собирается встроенным ассемблером); остаются расширенный EVEX (`disp8*N`, `{1toN}`, `{rn-sae}`) и стандартный TLS-синтаксис на `aarch64`/`arm`.

### B. Язык C, стандарты, предупреждения и расширения GNU
- [ ] **ABI и типы по платформам**:
  - Знаковость `char` по умолчанию (`__CHAR_UNSIGNED__` на `arm`/`aarch64`/`riscv64`/`ppc64le`).
  - Настоящий IEEE binary128 `long double` на `aarch64`, `riscv64`, `loongarch64`, `ppc64le` (сейчас `double`).
- [ ] **Полный набор диагностик и `-W*` предупреждений**: у `gcc` сильная сторона — статические предупреждения (`-Wall -Wextra -Wformat -Wuninitialized -Wshadow -Wconversion -Wstrict-prototypes` и др.) с точным `file:line:col` без паник (`panic!`/`.unwrap()` в `src/`).
- [ ] **Редкие GNU/ядерные расширения**: полная доводка `asm goto` и `.S` препроцессинга для сборки полного `vmlinux` Linux v6.12 (`defconfig`), редкие `__attribute__` / `__builtin_*`, GNU nested functions (если нужны для legacy-кода).
- [ ] **Другие языки драйвера `gcc`**: `g++` (C++17/20/23), `libstdc++`-совместимый Itanium ABI — сейчас `-x` принимает только C.

### C. Производительность сгенерированного кода (`-O2`/`-O3`) и оптимизатор
- [~] **Догнать `gcc -O2` на произвольном коде** (не только на IR-подмножестве):
  - [x] Добавлены CFG/RPO/dominators (`compute_rpo_and_doms`), **GVN**, **TBAA**, **LICM**, **полный SSA (`mem2reg_ssa` + `IrOp::Phi` + `eliminate_phis`)**, **IR-инлайнинг (`inline_ir_calls`)** и деление/остаток на произвольную константу (`magic_u32`/`magic_i32`) в `src/ir.rs`.
  - [x] В прямом эмиттере [src/ir_x86_emit.rs](src/ir_x86_emit.rs) реализованы `LocalAlias`, linear-scan с продлением через backedge, `copy_hints` coalescing, `imul_rri` и прямая запись в `dst_reg`.
  - [x] Добавлен RISC-V64 IR-бэкенд ([src/ir_riscv64.rs](src/ir_riscv64.rs), `t3..t6` + `s1..s11`, fused branch).
  - [ ] Расширить покрытие `try_lower_func` (локальные массивы/структуры/float/`goto`), добавить SROA, `[base + idx*scale + disp]`/`cmov`, IR-бэкенды для `loongarch64`/`ppc64le`/`arm`/`i386`, общую loop/SLP-векторизацию (SSE2/AVX2/AVX-512/NEON/RVV), `-Os`/`-Oz`, LTO и PGO.

### D. Отладка (DWARF), платформы и форматы
- [ ] **Расширение DWARF**: по-файловые таблицы при `#include` в теле функций, детальные поля `struct`/`union`/`enum`/`typedef`, lexical blocks (`DW_TAG_lexical_block`), макросы (`-g3`), `.debug_ranges` и DWARF для IR-оптимизированных функций (сейчас при `-g` IR отключается).
- [ ] **Не-Linux ОС и форматы**: Windows (PE/COFF, MSVC/MinGW ABI, SEH), macOS (Mach-O, Apple ABI), `wasm32` / bare-metal `*-none-eabi`.
- [ ] **Встроенный аналог сопутствующих утилит тулчейна**: `ar`, `ranlib`, `strip`, `objcopy`, `nm` (если заменять весь binutils+gcc стек).
