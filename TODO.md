# crusty — открытые задачи

> Версия `0.13.0` (`Cargo.toml`), **~69k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) на полном паритете по `Backend`-методам.
> Выполненные пункты (в т.ч. `libgcc`-независимость, DWARF v4 для всех 7 целей, SSA+SROA+GVN+TBAA+LICM+`Select`/`cmov`+SIB, IR-бэкенды для всех 7 целей, `DirectChunk` для `x86_64`, AVX2/SLP/NEON/RVV, LTO/PGO, `-Os`/`-Oz`, собственный `dynlink`/`crt1` и EVEX/TLS) убраны; ниже только реально открытые задачи без дублей.

Легенда: **[P1]** важное для корректности, тулчейна и производительности, **[P2]** желательно / редкие расширения.

---

## 1. Надёжность, диагностика, ABI и стандарты C (P1)

- [x] **Убрать `panic!`/`unreachable!` и `.unwrap()`/`.expect()` в `src/`**:
  - Заменены ~115 потенциальных паник/unwrap в `parser/intrinsics.rs`, `parser/{mod,decl,stmt,expr}.rs`, `cpp.rs`, `lexer.rs`, `ast.rs`, `dynlink.rs`, `main.rs`, `codegen/inline_asm.rs` на `Result`/диагностики и безопасные фолбэки.
- [x] **Полноценный набор `-W*` предупреждений**:
  - Реализованы `-Wall`, `-Wextra`, `-Wformat`, `-Wuninitialized`, `-Wshadow`, `-Wconversion`, `-Wstrict-prototypes`, `-Wreturn-type`, `-Wunused-variable`, `-Wunused-parameter`, `-w`, `-Wno-*` и `-Werror` с координатами `file:line:col` ([src/parser.rs](file:///home/darling/crusty/src/parser.rs), [src/main.rs](file:///home/darling/crusty/src/main.rs)).
- [x] **Платформенные ABI и типы**:
  - Знаковость `char` по умолчанию (`__CHAR_UNSIGNED__` на `arm`/`aarch64`/`riscv64`/`ppc64le`, а также `-funsigned-char`/`-fsigned-char`).
  - Настоящий IEEE binary128 `long double` на `aarch64`, `riscv64`, `loongarch64`, `ppc64le` через self-contained рантайм [src/f128_rt.rs](file:///home/darling/crusty/src/f128_rt.rs) и `f80_to_ieee128` (на `x86_64`/`i386` уже x87 `f80`).
- [ ] **Ядро Linux (`defconfig`, `make CC=crusty`) и реальные проекты**:
  - Доводка редких модификаторов `asm goto`, `.S` препроцессинга, редких `__attribute__`/`__builtin_*` (и при необходимости GNU nested functions) до полной сборки `vmlinux` `defconfig`.
  - Систематический прогон `busybox`, `lua`, `dwm`, `st`, `sqlite3`.
- [x] **Инструментация, PCH и флаги без поддержки**:
  - Реализованы `-fsanitize=undefined` (и `-fsanitize=address` с пробросом `-fsanitize=address` линковщику), `--coverage`/`-fprofile-arcs`/`-ftest-coverage`, `-fstack-protector*` (через [src/sanitize_rt.rs](file:///home/darling/crusty/src/sanitize_rt.rs)), `-ffunction-sections`/`-fdata-sections`, `.gch` PCH (`-x c-header` + авто-загрузка `-include`), `-fms-anonymous-structs` и `cargo-fuzz` харнесс ([fuzz/](file:///home/darling/crusty/fuzz/Cargo.toml)).

---

## 2. Оптимизатор, кодогенерация и скорость компиляции (P1/P2)

- [x] **Расширить покрытие IR (`src/ir.rs`) и регистровый аллокатор (`src/ir_x86_emit.rs`)**:
  - [x] Агрегатные инициализаторы (`agg_init` для массивов и структур) в `IrBuilder::try_lower_func`.
  - [x] Поддержка `float`/`double` в IR (`IrTy::F32`/`F64`, `Expr::Float`, guard в `strength_reduce`/`copy_and_const_prop`, SSE-кодогенерация в `src/ir_codegen.rs`, фолбэк `!has_float` на не-`x86_64`).
  - [x] Live-across-call анализ и live-range splitting вокруг `Call` (`split_live_ranges_around_calls` в `src/ir_x86_emit.rs`).
- [x] **Прямая эмиссия машинного кода (`DirectChunk`) для не-`x86_64` целей**:
  - [x] Прямой эмиттер в `src/ir_direct.rs` для `aarch64` (включая non-leaf `Call` с `DirectFix::A64Branch26`), `riscv64`, `arm`, `i386`, `loongarch64` и `ppc64le`.
- [x] **Память, аллокации фронтенда и параллелизм (`src/ast.rs`, `src/parser.rs`, `src/main.rs`)**:
  - [x] Базовые `TypeId(u32)`, `TypeInterner` и `AstArena<T>` в `src/ast.rs`; поднят `MAX_DEPTH` с `512` до `8192` в `src/parser.rs`.
  - [x] Параллельная компиляция независимых `.c` TU в `src/main.rs` (`std::thread::scope`, отключается через `CRUSTY_NO_PARALLEL_TU`).
  - [x] Проверено `slot() == 16` на `aarch64`/`riscv64`: на обеих архитектурах `push()`/`pop_second()` и вызовы сохраняют 16-байтное выравнивание `sp` (на `aarch64` обязательно аппаратно).
  - [x] Зафиксирован бенчмарк `sqlite3.c -O2`: `crusty` **3.00s** vs `clang -O2` **8.93s** (2.98× быстрее) vs `gcc -O2` **19.46s** (6.49× быстрее).
  - [x] Переведены все поля `Type` в AST и `Parser` (`Sym.ty`, `FuncDef.ret`, `Expr::Cast/Sizeof/VaArg/ComplexLit`, `struct_scopes`, `enum_scopes`, `file_linkage`) на `TypeId` / `TypeInterner` (`TID_*` для примитивов) и O(1) `AstArena<T>` (`src/ast.rs`, `src/parser.rs`, `src/codegen.rs`, `src/ir.rs`); в `Parser` добавлены `expr_arena`/`stmt_arena` *(перевод ~2.4k `Box<Expr>`/`Box<Stmt>` на `ExprId`/`StmtId` остаётся в плане рефакторинга раздела 3)*.

---

## 3. Архитектурный рефакторинг, ISA и DWARF (P2)

- [x] **Разбить монолиты `src/parser.rs` (~12.7k LoC) и `src/codegen.rs` (~9.6k LoC)**:
  - Выделены подмодули парсера (`src/parser/{mod,types,expr,stmt,decl,sema,intrinsics,inline_asm,attr}.rs`) и кодогенерации (`src/codegen/{mod,globals,inline_asm,fast_x64,stmt,expr,complex,simd}.rs`); target-зависимые inline-asm/ELF/vector16 хелперы вынесены в трейт `Backend` (`src/backend/mod.rs` + все 7 бэкендов).
- [x] **Редкие расширения ISA и эмуляция**:
  - Добавлены AVX-512 VNNI/BF16/FP16 в [src/asm/x86_vex.rs](file:///home/darling/crusty/src/asm/x86_vex.rs), сжатые 16-битные инструкции RISC-V (`RVC`) в [src/asm/riscv.rs](file:///home/darling/crusty/src/asm/riscv.rs) и AArch64 SVE в [src/asm/aarch64.rs](file:///home/darling/crusty/src/asm/aarch64.rs); живой прогон `loongarch64` и `ppc64le` (`-O2`, `-nostdlib`, `fib(10) == 55`) подтверждён под `qemu-loongarch64` и `qemu-ppc64le` (исправлены `syscall`/`break` в [src/asm/loongarch64.rs](file:///home/darling/crusty/src/asm/loongarch64.rs) и `slot_off` в [src/backend/ppc64.rs](file:///home/darling/crusty/src/backend/ppc64.rs)).
- [x] **Расширение DWARF**:
  - По-файловые таблицы `.file` при `#include`, детальные DIE для `struct`/`union`/`enum`/`typedef`, `DW_TAG_lexical_block` + `.debug_ranges`, макросы (`-g3`) -> `.debug_macro` и DWARF для IR-оптимизированных функций (`src/asm.rs`, `src/codegen/mod.rs`, `src/codegen/stmt.rs`, `src/main.rs`).

---

## 4. CI, документация и гигиена репозитория (P1)

- [x] **Усилить `.github/workflows/ci.yml`**:
  - Добавлены `cargo fmt --all -- --check` и `cargo clippy --workspace --all-targets -- -D warnings` (и `[lints.clippy]` в `Cargo.toml`).
- [ ] **Гигиена и безопасность**:
  - Ротация GitHub-токена и переход на SSH-ключи; удалить локальный `push_token.md`.
  - Почистить `tmp/` (`cool-logo.webp` сжат, `docs/` удалена).

---

## 5. Большие цели (отдельные проекты)

- [ ] **Не-Linux ОС и форматы**: Windows (PE/COFF, MSVC/MinGW ABI, SEH, `__declspec`), macOS (Mach-O, Apple ABI, dyld), `wasm32` / bare-metal `*-none-eabi`.
- [ ] **Остальные утилиты тулчейна и Bootstrap**: встроенные аналоги `ranlib`, `strip`, `objcopy`, `nm` (`--ar` уже реализован в `src/main.rs`), а также самохостинг / Bootstrap.

---

## 6. Цели для полной поддержки C++ (`crates/crusty-cxx`)

> Базовый C++ уже работает (`.cpp`/`.cc`/`.cxx`, `-x c++`, `-std=c++11..23`, `<c*>` заголовки, `extern "C"`, `namespace`, `using`, `class`, `new`/`delete`, `std::`, `bool`/`nullptr`/`noexcept`). Ниже — задачи до полноценного C++17/20/23.

- [ ] **Пространства имён, ссылки и система типов**:
  - Настоящие скоупы `namespace`, разрешение квалифицированных имён (`A::B::x`) и ADL.
  - Lvalue/rvalue-ссылки (`T&`, `T&&`), `decltype`, `enum class`, `constexpr`/`consteval` функции.
- [ ] **Перегрузка и Itanium C++ ABI mangling**:
  - Перегрузка функций и операторов, аргументы по умолчанию, `= default` / `= delete`.
  - Полный Itanium ABI name mangling (`_Z...`) для совместимости объектных файлов с `g++`/`clang++` и `libstdc++`.
- [ ] **Классы, наследование, `vtable`, RTTI и RAII**:
  - Методы с `this`, конструкторы/деструкторы, списки инициализации, семантика копирования и перемещения.
  - Реальный контроль доступа (`public`/`private`/`protected`, `friend`), одиночное/множественное/виртуальное наследование, `vtable`, `dynamic_cast` и `typeid`.
  - Детерминированный RAII (вызов деструкторов при выходе из скоупа/`return`/`break`/`goto`) и вызов конструкторов/деструкторов в `new`/`delete`.
- [ ] **Шаблоны, лямбды и исключения**:
  - Шаблоны функций/классов (частичная и полная специализация, variadic templates, SFINAE/concepts).
  - Лямбда-выражения (`[...](...){ ... }`) и генерация типов замыканий.
  - Исключения (`try`/`catch`/`throw`), генерация LSDA в `.eh_frame` и раскрутка стека (`_Unwind_RaiseException`).
- [ ] **Стандартная библиотека C++**:
  - Парсинг и компиляция системных заголовков `libstdc++`/`libc++` (`<vector>`, `<string>`, `<memory>`, `<iostream>`, `<algorithm>`) и автоподключение `-lstdc++` при линковке C++-кода.
