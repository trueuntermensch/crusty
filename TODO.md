# crusty — открытые задачи

> Версия `0.12.0` (`Cargo.toml`), **~66.6k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) на полном паритете по `Backend`-методам.
> Выполненные пункты (в т.ч. `libgcc`-независимость, DWARF v4 для всех 7 целей, SSA+SROA+GVN+TBAA+LICM+`Select`/`cmov`+SIB, IR-бэкенды для всех 7 целей, `DirectChunk` для `x86_64`, AVX2/SLP/NEON/RVV, LTO/PGO, `-Os`/`-Oz`, собственный `dynlink`/`crt1` и EVEX/TLS) убраны; ниже только реально открытые задачи без дублей.

Легенда: **[P1]** важное для корректности, тулчейна и производительности, **[P2]** желательно / редкие расширения.

---

## 1. Надёжность, диагностика, ABI и стандарты C (P1)

- [ ] **Убрать `panic!`/`unreachable!` и `.unwrap()`/`.expect()` в `src/`**:
  - Заменить ~200+ потенциальных паник на нормальные диагностики с `file:line:col`.
- [ ] **Полноценный набор `-W*` предупреждений**:
  - Статические проверки (`-Wall`, `-Wextra`, `-Wformat`, `-Wuninitialized`, `-Wshadow`, `-Wconversion`, `-Wstrict-prototypes`) с точными координатами `file:line:col`.
- [ ] **Платформенные ABI и типы**:
  - Знаковость `char` по умолчанию (`__CHAR_UNSIGNED__` на `arm`/`aarch64`/`riscv64`/`ppc64le` — сейчас `char` всегда знаковый).
  - Настоящий IEEE binary128 `long double` на `aarch64`, `riscv64`, `loongarch64`, `ppc64le` (сейчас `double`; на `x86_64`/`i386` уже x87 `f80`).
- [ ] **Ядро Linux (`defconfig`, `make CC=crusty`) и реальные проекты**:
  - Доводка редких модификаторов `asm goto`, `.S` препроцессинга, редких `__attribute__`/`__builtin_*` (и при необходимости GNU nested functions) до полной сборки `vmlinux` `defconfig`.
  - Систематический прогон `busybox`, `lua`, `dwm`, `st`, `sqlite3`.
- [ ] **Инструментация и PCH**:
  - Реальная реализация `-fsanitize=...` (ASan/UBSan/TSan/MSan) + `cargo-fuzz`, `--coverage` и бинарных `.gch` PCH (сейчас флаги без рантайм-инструментации).

---

## 2. Оптимизатор, кодогенерация и скорость компиляции (P1/P2)

- [ ] **Расширить покрытие IR (`src/ir.rs`) и регистровый аллокатор (`src/ir_x86_emit.rs`)**:
  - Поддержать `float`/`double` и агрегатные инициализаторы (`agg_init`) в `IrBuilder::try_lower_func`.
  - Добавить live-range splitting и live-across-call анализ для caller-saved регистров.
- [ ] **Прямая эмиссия машинного кода (`DirectChunk`) для не-`x86_64` целей**:
  - Перенести прямой байтовый эмиттер без текстового `.s` round-trip на `aarch64` и остальные 5 архитектур.
- [ ] **Память, аллокации фронтенда и параллелизм (`src/ast.rs`, `src/parser.rs`, `src/main.rs`)**:
  - Ввести type interning (`TypeId(u32)`) вместо повсеместного `.clone()` на `Type` и перевести AST на bump/arena-аллокатор.
  - Убрать жёсткие лимиты рекурсии (`MAX_DEPTH=512`, стек потока 256 МБ) на крупных TU.
  - Распараллелить компиляцию независимых `.c` TU в `src/main.rs` (и опционально независимых функций в одном TU).
  - Уменьшить размер стекового слота (`slot() == 16`) на `aarch64`/`riscv64` и регулярно фиксировать бенчмарки (`sqlite3.c` / реальные проекты vs `gcc -O2` и `clang -O2`).

---

## 3. Архитектурный рефакторинг, ISA и DWARF (P2)

- [ ] **Разбить монолиты `src/parser.rs` (~12.7k LoC) и `src/codegen.rs` (~9.6k LoC)**:
  - Выделить подмодули парсера (`types`, `expr`, `stmt`, `decl`, `sema`, `intrinsics`, `inline_asm`, `attr`) и вынести оставшиеся `Target::`-ветки кодогенерации в трейт `Backend`.
- [ ] **Редкие расширения ISA и эмуляция**:
  - Редкие AVX-512 (VNNI/BF16/FP16) в `src/asm/x86_vex.rs`, сжатые инструкции RISC-V (`RVC`), AArch64 SVE, живой прогон `loongarch64` и `ppc64le` под `qemu-*`.
- [ ] **Расширение DWARF**:
  - По-файловые таблицы при `#include` в теле функций, детальные поля `struct`/`union`/`enum`/`typedef`, `DW_TAG_lexical_block`, макросы (`-g3`), `.debug_ranges` и DWARF для IR-оптимизированных функций (сейчас при `-g` IR отключается).

---

## 4. CI, документация и гигиена репозитория (P1)

- [ ] **Усилить `.github/workflows/ci.yml`**:
  - Добавить `cargo clippy --all-targets -- -D warnings` и `cargo fmt --check`.
- [ ] **Гигиена, безопасность и документация**:
  - Ротация GitHub-токена и переход на SSH-ключи; удалить локальный `push_token.md`.
  - Почистить `tmp/` (**1.9 ГБ**), сжать `cool-logo.webp` (**999 КБ**).
  - Актуализировать `docs/DETAILS.md` под `v0.12.0`.

---

## 5. Большие цели (отдельные проекты)

- [ ] **Полноценный C++ фронтенд (`g++`, C++17/20/23)**: ссылки, `namespace`, перегрузка, шаблоны, классы/vtable, RAII, исключения, RTTI, Itanium ABI mangling (`-x` сейчас принимает только C).
- [ ] **Не-Linux ОС и форматы**: Windows (PE/COFF, MSVC/MinGW ABI, SEH, `__declspec`), macOS (Mach-O, Apple ABI, dyld), `wasm32` / bare-metal `*-none-eabi`.
- [ ] **Остальные утилиты тулчейна и Bootstrap**: встроенные аналоги `ranlib`, `strip`, `objcopy`, `nm` (`--ar` уже реализован в `src/main.rs`), а также самохостинг / Bootstrap.
