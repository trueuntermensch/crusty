# crusty — открытые задачи

> Версия `0.11.5`, **~53k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) — все 7 на полном паритете по `Backend`-методам (`YES`/`NP`, 0 пропусков).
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
- [ ] **LTO** (`-flto`, thinLTO), **полный DWARF** (`.dwo`, типы, макросы, `DW_OP_*`), **Sanitizers** (ASan/UBSan/TSan/MSan) + `cargo-fuzz`, **PGO**, **самохостинг / Bootstrap**.
