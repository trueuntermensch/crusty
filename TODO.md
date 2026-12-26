# crusty — открытые задачи

> Версия `0.13.0` (`Cargo.toml`), **~69k LoC**, 7 целей (`x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`) на полном паритете по `Backend`-методам.
> Выполненные пункты (в т.ч. `libgcc`-независимость, DWARF v4 с `.debug_ranges`/`.debug_macro` для всех 7 целей, SSA+SROA+GVN+TBAA+LICM+`Select`/`cmov`+SIB, IR-бэкенды и `DirectChunk` для всех 7 целей, `F32`/`F64` IR, AVX2/AVX-512/NEON/RVV/RVC/SVE, LTO/PGO, `-Os`/`-Oz`, `-W*`, `-fsanitize=*`, PCH, `TypeId`/`AstArena`, разбиение модулей, собственный `dynlink`/`crt1` и EVEX/TLS) убраны; ниже только реально открытые задачи без дублей.

Легенда: **[P1]** важное для корректности, тулчейна и производительности, **[P2]** желательно / редкие расширения.

---

## 1. Надёжность, ядро Linux и тулчейн (P1)

- [ ] **Ядро Linux (`defconfig`, `make CC=crusty`) и реальные проекты**:
  - Доводка редких модификаторов `asm goto`, `.S` препроцессинга, редких `__attribute__`/`__builtin_*` (и при необходимости GNU nested functions) до полной сборки `vmlinux` `defconfig`.
  - Систематический прогон `busybox`, `lua`, `dwm`, `st`, `sqlite3`.

---

## 2. Оптимизатор и скорость исполнения (догнать и обогнать `gcc -O2`) (P1)

- [ ] **100% покрытие IR без отката на стековую машину**:
  - Поддержка `struct`-аргументов и возврата по значению (`sret`), `va_arg`, VLA/`alloca` и `inline asm` в `IrBuilder` ([src/ir.rs](file:///home/darling/crusty/src/ir.rs), [src/codegen/mod.rs](file:///home/darling/crusty/src/codegen/mod.rs)), чтобы горячие функции в `sqlite3` и `stb_image` не уходили в стековую кодогенерацию.
- [ ] **Графовый распределитель регистров с приоритетом циклов**:
  - Замена линейного скана с `Loc::Spill` в [src/ir_x86_emit.rs](file:///home/darling/crusty/src/ir_x86_emit.rs) на раскраску графа (Chaitin-Briggs / IRC), коалесцинг `mov`-ов и вытеснение переменных по глубине циклов.
- [ ] **Кросс-TU и агрессивный инлайнинг**:
  - Расширение `inline_ir_calls_with_budget` ([src/ir.rs](file:///home/darling/crusty/src/ir.rs)) за пределы одной единицы трансляции (`miniz`, `sqlite3`) и специализация константных аргументов.
- [ ] **Общие цикловые оптимизации и широкая векторизация**:
  - Развёртка циклов (loop unrolling), индукционный анализ (IV strength reduction / SCEV), jump threading, tail duplication и векторизация байтовых/строковых циклов (`memcpy`-паттерны, помимо узких `i32`/`u32` редукций и 4-wide SLP).
- [ ] **Instruction selection и peephole на уровне `gcc`**:
  - Прямая генерация сложной адресации `[base + index*scale + disp]` без лишних `addq`, instruction scheduling и замена цепочек `if-else` на таблицы переходов / ветвление с предсказанием.

---

## 3. Архитектурный рефакторинг (P2)

- [ ] **Перевод AST на индексные арены (`ExprId` / `StmtId`)**:
  - Заменить ~2.4k `Box<Expr>`/`Box<Stmt>` на индексы в `expr_arena`/`stmt_arena` (`Parser` уже содержит заготовки в [src/ast.rs](file:///home/darling/crusty/src/ast.rs)).

---

## 4. Гигиена и безопасность (P1)

- [ ] **Гигиена и безопасность**:
  - Ротация GitHub-токена и переход на SSH-ключи; удалить локальный `push_token.md`.
  - Почистить `tmp/`.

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
- [ ] **Стандартная библиотека C++**:
  - Парсинг и компиляция системных заголовков `libstdc++`/`libc++` (`<vector>`, `<string>`, `<memory>`, `<iostream>`, `<algorithm>`) и автоподключение `-lstdc++` при линковке C++-кода.
