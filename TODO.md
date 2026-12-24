# crusty — открытые задачи

> Версия `0.11.5`, **~54k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) — все 7 на полном паритете по `Backend`-методам (`YES`/`NP`, 0 пропусков).
> Все выполненные пункты убраны; ниже только реально открытые задачи.

Легенда: **[P1]** важное для корректности, тулчейна и оптимизаций, **[P2]** желательно / редкие расширения, **Большие цели** — отдельные крупные проекты.

---

## 1. Баги, предупреждения и безопасность (P1)

- [ ] **Починить 4 warning'а в `src/parser.rs`**:
  - `src/parser.rs:7709`: дубль `"srli"` в `matches!(stem, "slli" | "srli" | "srai" | "sllv" | "srli" | "srlv" | "srav")` (`unreachable_pattern`).
  - `src/parser.rs:7548`: лишние скобки в `if (stem == "cmp" && ...)` (`unused_parens`).
  - `src/parser.rs:7049`: неиспользуемый `mut`.
  - `src/parser.rs:7047` (`7095`, `7171` и др.): неиспользуемые helper-методы (`dead_code`).
- [ ] **Убрать оставшиеся `panic!`/`unreachable!` и `.unwrap()`/`.expect()` в `src/`**:
  - Заменить паники на неподдерживаемых редких путях (например, `Decimal128` return на `i386`, неподдерживаемый `complex` elem type) на нормальные диагностики с `file:line:col`.
- [ ] **Стандартный синтаксис TLS для внешнего `clang`/GNU `as`**:
  - На `aarch64` и `arm` сейчас эмитятся внутренние релокации `:tls_gd:`/`:tls_gd_lo12:` и `:tls_gd_lo16:`/`:tls_gd_hi16:`, которые принимает встроенный ассемблер `crusty`, но отклоняет `clang`.
- [ ] **Полная независимость от `libgcc` для `_Decimal32/64/128`**:
  - `__int128`, i386 64-bit `div`/`mod`, ARM `u64->f64` и `_Complex` division уже без `libgcc`; остались только `__bid_*` вызовы для `_Decimal32/64/128`.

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
  - Актуализировать `README.ru.md`, `README.es.md` и `docs/DETAILS.md` под `0.11.5`.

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
  - [x] Добавлен базовый `aarch64` IR-бэкенд (`src/ir_aarch64.rs`).
  - [ ] Добавить `riscv64`, `loongarch64`, `ppc64le`, `arm`, `i386`.

### Фаза 2 — Настоящая SSA + быстрые проходы оптимизатора (`src/ir.rs`)
- [ ] **SSA + `mem2reg` + SROA**:
  - [x] Добавлены `mem2reg_local`, `dse`, `strength_reduce` (`* 2^k`, unsigned `/ 2^k`, `% 2^k`), `prune_unreachable_blocks`, расширенный const folding.
  - [ ] Полноценные dominators / φ-функции (Braun et al.) и SROA для полей локальных структур.
- [ ] **Слитые проходы (3–4 за один прогон)**:
  1. `copy/const prop` + `folding` + `strength reduction` (`* 2^k`, `/ 2^k`, `% 2^k`, `x * 3/5/9 -> lea`).
  2. `GVN / CSE` + `LICM` (вынос инвариантных вычислений и `load` из циклов).
  3. `DCE` + `DSE` (удаление мёртвых вычислений и перезаписываемых `store`).
  4. Базовый **alias analysis** (`restrict` + TBAA по типу указателя) для безопасного `LICM`/`DSE`.
- [ ] **Полноценный регистровый аллокатор** (`src/ir_codegen.rs`):
  - Заменить ограничение «4 callee-saved GPR + 4 FPR» на **linear scan** (с опциональным spill-slot coalescing) поверх **всех** свободных GPR и FP/SIMD регистров цели (`rax..r15`, `xmm0..15`, `x0..x28`, `d0..d31` и т.д.).
  - Учитывать live-across-call: переменные, живущие через вызов, получают callee-saved; короткие временные — caller-saved без пролога/эпилога.
- [ ] **Instruction selection и peepholes**:
  - Свёртка сложных addressing modes (`[base + idx*scale + disp]`), замена коротких `if (c) x = a; else x = b;` на `cmov`/`csel`, устранение лишних `mov`/`push`/`pop` на границах блоков.
  - Cost-model инлайнинг: учитывать число узлов, наличие циклов, константных аргументов и `always_inline`/`noinline`.

### Фаза 3 — Автовекторизация и ускорение исполнения циклов
- [ ] **Общая векторизация простых циклов (loop + SLP)** вместо 2 захардкоженных SSE2-паттернов:
  - Определение unit-stride массивов без aliasing (runtime alias check или `restrict`), редукции (`+`, `min`, `max`, `^`), unroll ×4 с scalar epilogue.
  - Кодогенерация под **SSE2 / AVX2 / AVX-512** (используя готовый `src/asm/x86_vex.rs`), затем **NEON** (`aarch64`/`arm`) и **RVV** (`riscv64`).
- [ ] **LTO и PGO (позже)**:
  - Сериализация компактного IR в секцию `.crusty.ir` объектного файла для кроссмодульного инлайнинга/DCE (`-flto`).
  - Edge/value profiling (`-fprofile-generate` / `-fprofile-use`) для раскладки горячих веток и порогов инлайнинга.

### Фаза 4 — Ускорение самой компиляции (ещё ×3–5 на больших TU)
- [~] **Убрать текстовый round-trip через `.s`**:
  - [x] Реализована прямая эмиссия машинного кода `x86_64` в `DirectChunk` (`src/ir_x86_emit.rs` + `Asm::emit_chunk` + `CodeGen::finish_elf`): на 2 000 функциях `-O2 -c` ускорился с `92.3 мс` до **`67.1 мс`** (быстрее, чем `-S` `76.5 мс`, и **в 38.3× быстрее `gcc -O2 -c`** `2569.6 мс`). `.rodata` строки и FP/f80-константы пишутся сырыми байтами напрямую.
  - [ ] Перенести `LocalAlias`/коалесинг регистров, прямые `imm`/mem-операнды и SSE2-векторизацию в `src/ir_x86_emit.rs`, чтобы вернуть время исполнения `fib`/`intloop` с `10ms`/`123ms` к `5ms`/`21ms` при сохранении `67ms` компиляции; затем распространить прямой эмиттер на `aarch64` и остальные цели.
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
