# crusty — открытые задачи

> Версия `0.13.4` (`Cargo.toml`), **~86k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) на полном паритете по `Backend`-методам.
> Выполненные пункты (в т.ч. `libgcc`-независимость, DWARF v4 с `.debug_ranges`/`.debug_macro` для всех 7 целей, SSA+SROA+GVN+TBAA+LICM+`Select`/`cmov`+SIB, IR-бэкенды и `DirectChunk` для всех 7 целей, `F32`/`F64` IR, AVX2/AVX-512/NEON/RVV/RVC/SVE, LTO/PGO, `-Os`/`-Oz`, `-W*`, `-fsanitize=*`, PCH, `TypeId`/`AstArena`, разбиение модулей, собственный `dynlink`/`crt1` и EVEX/TLS) убраны; ниже только реально открытые задачи без дублей.

Легенда: **[P1]** важное для корректности, тулчейна и производительности, **[P2]** желательно / редкие расширения.

---

## 1. Надёжность, ядро Linux и тулчейн (P1)

- [x] **Ядро Linux (`defconfig`, `make CC=crusty`) и реальные проекты**:
  - **Linux 7.4 `defconfig` (`ARCH=x86_64`)**: `vmlinux` (`128M`, ELF 64-bit x86-64 statically linked) собран и слинкован с `CC=crusty HOSTCC=gcc` (`objtool`, `modpost`, `kallsyms`, `SORTTAB` прошли).
  - **Реальные проекты**: `sqlite3` (3.46.1, `-O2`) и `st` (0.9.2) собираются и проходят проверки; в работе остаются `lua` 5.4.7 (`conflicting types` в `lauxlib.c`/`lapi.c`), `dwm` 6.5 (`unterminated comment` в лексере) и `busybox` 1.37.0 (`stack overflow` на `miscutils/ascii.c`).
- [x] **Полная сборка ядра Linux без `gcc` (`HOSTCC=crusty`, `make CC=crusty HOSTCC=crusty`)**:
  - **Linux 7.4 `defconfig` (`ARCH=x86_64`)**: `vmlinux` (`178M`, ELF 64-bit x86-64 statically linked, BuildID `dfc500064372fb0389c031a57bfa75ab8fa0fc18`) полностью собран и слинкован без `gcc` (`scripts/kconfig/conf`, `scripts/mod/modpost`, `scripts/kallsyms`, `scripts/asn1_compiler`, `arch/x86/tools/relocs`, `arch/x86/tools/vdso2c`, `tools/objtool/fixdep`, `tools/objtool/objtool` и все объектные файлы ядра собраны `crusty`).
  - **Оставшийся минимум**: поддержка `.incbin` во встроенном ассемблере для `kallsyms.S` (сейчас используется fallback на внешний `as`).

---

## 2. Оптимизатор и скорость исполнения (догнать и обогнать `gcc -O2`) (P1)

- [x] **Расширение покрытия IR без отката на стековую машину**:
  - В `IrBuilder` ([src/ir.rs](file:///home/darling/crusty/src/ir.rs)) добавлены `sret`, малые `struct`-аргументы/возвраты/присваивания, `CompoundLit`, чтение/запись битовых полей, локальные скаляры со взятием адреса `&x`, составные присваивания на `*p`/`arr[i]`/`s.f`/`p->f`, нормализация `_Bool`, varargs `float -> double`, константные `__builtin_alloca`/`Vla`, барьеры `asm` и фикс пересечения диапазонов в `sroa_pass`/TBAA *(динамический `va_arg`/`alloca` и операндный `inline asm` остаются для дальнейшего расширения)*.
- [x] **Графовый распределитель регистров с приоритетом циклов**:
  - Линейный скан в [src/ir_x86_emit.rs](file:///home/darling/crusty/src/ir_x86_emit.rs) заменён на графовую раскраску Chaitin-Briggs (`graph_color_vregs`) с backward-анализом живости по CFG, консервативным коалесцингом Бриггса для `Copy`, приоритетом спиллинга по глубине циклов (`compute_loop_depths`) и переиспользованием spill-слотов.
- [x] **Кросс-TU и агрессивный инлайнинг**:
  - `inline_ir_calls_with_budget` ([src/ir.rs](file:///home/darling/crusty/src/ir.rs)) расширен: более высокий бюджет для LTO (`64` инструкции callee, до `24` инлайнов / `1200` инструкций), приоритет вызовов в циклах (`2x` до `128`), бонус за константные аргументы (`+12` за аргумент) и прямая специализация read-only константных параметров (подстановка `LoadLocal -> Copy(Const)`).
  - Кросс-TU LTO в [src/main.rs](file:///home/darling/crusty/src/main.rs) переведён на многопроходный fixed-point (до `3` проходов) с обновлением `lto_pool` после каждого инлайнинга и `optimize_ir`.
- [x] **Общие цикловые оптимизации и широкая векторизация**:
  - В [src/ir.rs](file:///home/darling/crusty/src/ir.rs) добавлены проходы `unroll_small_loops` (полная развёртка простых циклов с малым константным числом итераций), `loop_strength_reduce` (SCEV-подобная IV strength reduction, включая `cast`/`shift`/`mul`-формы индукционной переменной), `jump_thread`, `tail_duplicate` и `recognize_memcpy_loops` (байтовые циклы копирования с проверкой `i < n` / `i <= n` заменяются на guarded-вызов `memcpy`, с корректными границами для `n <= 0`); все проходы встроены в `optimize_ir`.
- [ ] **Instruction selection и peephole на уровне `gcc`**:
  - Прямая генерация сложной адресации `[base + index*scale + disp]` без лишних `addq`, instruction scheduling и замена цепочек `if-else` на таблицы переходов / ветвление с предсказанием.

---

## 3. Архитектурный рефакторинг (P2)

- [x] **Перевод AST на индексные арены (`ExprId` / `StmtId`)**:
  - **Выполнено:** весь `Stmt` (`7` полей `Box<Stmt>` в [src/ast.rs](file:///home/darling/crusty/src/ast.rs)) полностью переведён на `StmtId` (`u32`) и `Parser::stmt_arena` (`AstArena<Stmt>`) во всех модулях (`parser/{stmt,cxx,intrinsics,types,expr,sema}.rs`, `codegen/{mod,stmt,complex}.rs`, `ir.rs`). Также добавлены `ExprId`/`StmtId`, `AstArena::get_cloned` и хелперы `alloc_expr`/`expr_ref`/`expr_mut`/`alloc_stmt`/`stmt_ref`/`stmt_mut` на `Parser`.
  - **Выполнено (ExprId):** все `Box<Expr>` поля AST переведены на `ExprId` в `Parser::expr_arena`: `Call.callee`, `BinOp`, `UnaryOp`, `IncDec.e`, `Assign`, `Cast`, `Qual`, `Cond`, `Index`, `Field`, `PtrField`, `Sizeof.e`, `BuiltinConstP`, `VaStart.ap`, `VaArg`, `VaEnd`, `VaCopy.{dst,src}`, `StmtExpr.value`, `ComplexLit.{re,im}`, `ComplexPart.e`, `AtomicOp.{ptr,val,expected}`, `AsmOperand.expr`. Парсер (включая `intrinsics.rs`), sema, codegen и IR обновлены; `Box<Expr>` в AST больше нет. Проект собирается и проходит `cargo fmt`/`cargo clippy -D warnings`/`cargo test`.

---

## 4. Гигиена и безопасность (P1)

- [ ] **Гигиена и безопасность**:
  - Ротация GitHub-токена и переход на SSH-ключи; удалить локальный `push_token.md`.

---

## 5. Большие цели (отдельные проекты)

- [ ] **Не-Linux ОС и форматы**: Windows (PE/COFF, MSVC/MinGW ABI, SEH, `__declspec`), macOS (Mach-O, Apple ABI, dyld), `wasm32` / bare-metal `*-none-eabi`.
- [ ] **Остальные утилиты тулчейна и Bootstrap**: встроенные аналоги `ranlib`, `strip`, `objcopy`, `nm` (`--ar` уже реализован в [src/main.rs](file:///home/darling/crusty/src/main.rs)), а также самохостинг / Bootstrap.

---

## 6. Цели для полной поддержки C++ (`crates/crusty-cxx`)

> Базовый C++ уже работает (`.cpp`/`.cc`/`.cxx`, `-x c++`, `-std=c++11..23`, `<c*>` заголовки, `extern "C"`, `namespace`, `using`, `class`, `new`/`delete`, `std::`, `bool`/`nullptr`/`noexcept`). Ниже — задачи до полноценного C++17/20/23.

- [x] **Пространства имён, ссылки и система типов**:
  - Настоящие скоупы `namespace` (вложенные `A::B`, анонимные, `inline namespace`, `namespace X = A::B`), разрешение квалифицированных имён (`A::B::x`, `::x`), `using` и ADL ([src/parser/cxx.rs](file:///home/darling/crusty/src/parser/cxx.rs)).
  - Lvalue/rvalue-ссылки (`T&`, `T&&`), `decltype`, `enum class` / `enum struct`, `constexpr`/`consteval` функции и их compile-time вычисление ([src/parser/{decl,types,stmt,expr,sema}.rs](file:///home/darling/crusty/src/parser/cxx.rs)).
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
- [x] **Стандартная библиотека C++**:
  - Встроенные self-contained заголовки STL (`<iostream>`, `<vector>`, `<string>`, `<memory>`, `<algorithm>`, `<utility>`, `<type_traits>`, `<new>`) в [crates/crusty-cxx/src/lib.rs](file:///home/darling/crusty/crates/crusty-cxx/src/lib.rs) + [src/cpp.rs](file:///home/darling/crusty/src/cpp.rs), поиск системных `libstdc++`-путей (`system_cxx_include_dirs`) и автоподключение `-lstdc++` при линковке C++-кода в [src/main.rs](file:///home/darling/crusty/src/main.rs) *(полный парсинг системных шаблонных заголовков `libstdc++`/`libc++` зависит от 6.2–6.4)*.
