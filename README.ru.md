> **Языки:** [English](README.md) · [Español](README.es.md) · [Русский](README.ru.md)

<div align="center">
  <img src="cool-logo.webp" alt="crusty logo" width="240" />
  <h1>crusty — компактный C-компилятор на Rust</h1>
</div>

`crusty` — компактный C-компилятор на Rust (~69k строк вместе с семью бэкендами и базовой поддержкой C++)
и полноценным token-stream препроцессором.
Умеет генерировать машинный код ELF **напрямую из CFG IR** (в обход текстового `.s` через `src/ir_x86_emit.rs` для `x86-64` и `src/ir_direct.rs` для `aarch64`/`arm`/`i386`/`riscv64`/`loongarch64`/`ppc64le`),
выдаёт GNU-ассемблер для **x86-64**, **AArch64**, **ARM32**, **i386**, **RISC-V64**, **LoongArch64** и **PowerPC64 LE**,
собирает собственный вывод встроенным ассемблером (ELF-объекты пишутся напрямую, включая x86 VEX/EVEX для AVX/AVX2/AVX-512),
линкером — freestanding-программы, а hosted-линковку делегирует системному тулчейну —
компилятор остаётся компактным и переносимым на Linux/BSD.

## почему?

я ненавижу GNU. старый легаси-код, который едва работает на твоей машине, всегда хуже чего-то нового и быстрого.
имхо gcc/clang слишком жирные и раздутые.
чем меньше кода — тем меньше уязвимостей и тем быстрее компиляция.
безопасность памяти, читаемость кода и всё такое тоже важны.
я постараюсь догнать gcc по производительности с куда меньшей кодовой базой, но до уровня инструмента на каждый день ещё далеко.

## Срез производительности

Реальные C-проекты на Intel i5-13400F, `gcc 16.2.1`, `clang 23.1.7`, `crusty 0.11.5` (время компиляции / выполнения, медиана):

| Проект (нагрузка) | `crusty` (компиляция / выполнение) | `gcc -O2` | `clang -O2` |
|---|---:|---:|---:|
| **`sqlite3` 3.46.1** (сборка + 30k строк SQL) | **2 725 мс** / 208 мс | 25 026 мс / 42 мс | 12 018 мс / 46 мс |
| **`miniz`** (4 файла + 20×256 КБ compress/decompress) | **310 мс** / 56 мс | 1 724 мс / 12 мс | 729 мс / 11 мс |
| **`stb_image`** (512×512 PNG encode + 10× decode) | **346 мс** / 189 мс | 2 415 мс / 24 мс | 1 305 мс / 23 мс |
| **`chibicc`** (сборка + полный `make test`) | **468 мс** / 2 151 мс | 1 747 мс / 1 990 мс | 831 мс / 2 161 мс |

Коротко: компиляция **в 3.7×–9.2× быстрее `gcc -O2`** и **в 1.8×–4.4× быстрее `clang -O2`** на реальных кодовых базах (включая `sqlite3.c` на ~250k строк), а прогон `chibicc` (`make test`) уже на уровне/быстрее `clang -O2` (`2 151 мс` vs `2 161 мс`). В `0.12.0` (`TypeId`/`TypeInterner`, `AstArena`, `F32`/`F64` IR, параллельная компиляция TU) `sqlite3.c -O2` компилируется за **3.00 с** против **8.93 с** у `clang -O2` и **19.46 с** у `gcc -O2`.

## Сборка

```sh
cargo build --release
# бинарник: target/release/crusty (~5.0 MB со всеми 7 целями)

# Сборка под конкретные цели / embedded (меньше размер бинарника):
cargo build --release --no-default-features --features x86_64   # ~4.1 MB (-17%)
cargo build --release --no-default-features --features riscv64  # ~3.7 MB (-26%)
cargo build --release --no-default-features --features "x86_64,aarch64"
```

Доступные feature-флаги: `all-targets` (`default`), `x86_64`, `aarch64`, `arm`, `i386`, `riscv64`, `loongarch64`, `ppc64le`, `cxx` (`default`, крейт поддержки C++ `crates/crusty-cxx`), `dwarf` (`default`, отладочная информация DWARF v4), `vex`/`no-vex` (`vex` в `default`, кодировщик x86 VEX/EVEX), `decimal` (`default`, рантайм `_Decimal32/64/128`), `dynlink` (`default`, встроенный динамический линкер). Также доступен `--profile embedded` (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`).

## Использование

```sh
crusty hello.c                     # -> hello.out (x86-64 по умолчанию)
crusty hello.c -o hello            # явный вывод
crusty hello.c -S                  # только ассемблер (hello.out.s)
crusty hello.c --keep-asm          # сохранить .s рядом с исполняемым
crusty hello.c --parse-only        # только фронтенд (проверка синтаксиса)
crusty hello.c --linker=clang      # выбор драйвера ассемблера/линкера
crusty hello.c --target=aarch64    # x86_64 | aarch64 | arm | i386 (или x86) | riscv64 | loongarch64 | ppc64le
```

Кросс-компиляция использует обычный драйвер цели (`aarch64-linux-gnu-gcc`,
`arm-linux-gnueabihf-gcc`, `riscv64-linux-gnu-gcc`, `loongarch64-linux-gnu-gcc`; для i386 — `gcc -m32`) или
любой `--linker`, понимающий выданный
ассемблер. `--target=arm` — AAPCS32, `long` 32-битный; i386 — ILP32 с
cdecl-стеком аргументов и x87-FP; RISC-V64 и LoongArch64 — LP64D. Быстрый тест:
`./quicktest.sh`.

## Архитектура

| Этап | Файл | Заметки |
|-------|------|-------|
| Препроцессор | `src/cpp.rs` | token-stream макросы, условия и include |
| Лексер | `src/lexer.rs` | токенизатор, escapes и склейка строк |
| Парсер | `src/parser/{mod,types,expr,stmt,decl,sema,intrinsics,inline_asm,attr}.rs` | рекурсивный спуск, таблица символов, layout struct, интернирование `TypeId` |
| AST | `src/ast.rs` | `TypeId`/`TypeInterner`, `AstArena<T>`, выражения, стейтменты, размеры/выравнивание |
| C++20 | `crates/crusty-cxx/` | опциональный крейт фронтенда C++20 (feature `cxx`) |
| IR и опт. | `src/ir.rs`, `src/ir_codegen.rs`, `src/ir_aarch64.rs`, `src/ir_riscv64.rs`, `src/ir_x86_emit.rs`, `src/ir_direct.rs` | CFG IR (`F32`/`F64` + целочисленный SSA), GVN, TBAA, const/copy prop, DSE, strength reduction, CSE, DCE, LICM, SSE2/AVX2-векторизация, live-range splitting, прямые ELF-эмиттеры |
| Codegen | `src/codegen/{mod,globals,inline_asm,fast_x64,stmt,expr,complex,simd}.rs` | независимый от цели обход AST (стек-машина) + прямая запись ELF (`finish_elf`) |
| Бэкенды | `src/backend/{x86_64,aarch64,arm,i386,riscv64,loongarch64,ppc64}.rs` | выбор инструкций, ABI, peephole |
| Ассемблер | `src/asm.rs`, `src/asm/*.rs`, `src/elf.rs` | встроенный ELF-ассемблер для всех 7 целей (вкл. `src/asm/x86_vex.rs` для AVX/AVX2/AVX-512/FMA3/BMI1/2) |
| Линкер | `src/link.rs`, `src/dynlink.rs` | встроенный статический линкер с `--gc-sections` (`-nostdlib`), динамическая линковка/`-shared` на x86-64 |
| Driver | `src/main.rs` | CLI, запуск ассемблера/линкера |

Модель значений: результат в аккумуляторе (`%rax`/`eax`, `x0`, `r0:r1`, `a0`);
`acc = правое`, `second = левое`. Временные — на стеке. x86-64: мини
регистровый аллокатор (`r12`–`r15` для целых, `xmm8`–`xmm11` для `double`,
только в функциях с циклами, исключая `&x` и FP32) + peephole-проход
(слияние cmp+jcc, `push`/`pop`, `incq`, reduction `*2^n`, формы `x += e`,
чистка XMM). Полного регаллока нет, инлайнинга нет.

## Поддерживаемый сабсет

- **Цели (7)**: `x86_64`, `aarch64`, `arm` (AAPCS32), `i386` (ILP32), `riscv64` (LP64D), `loongarch64` (LP64D), **`ppc64le`** (ELFv2 ABI).
- **Стандарт C**: ядро C99/C11/C17/C23 (`-std=c89|c99|c11|c17|c23|gnu*`) — скаляры, указатели, массивы, struct/union с выравниванием, designated- и compound-инициализаторы, bitfields, `goto`, VLA, `static`-локальные, указатели на функции, variadic-вызовы (`va_list` в определениях на x86-64/i386), `_Bool`, `_Static_assert`, `_Alignas`/`_Alignof`, `_Generic`, `_Atomic`, `_Thread_local`, `_Complex`, `_BitInt(<=128)`, `__int128`, `auto`, `constexpr`, `typeof`, `nullptr`, `[[...]]`, `__attribute__`, `_Decimal32/64/128`.
- **Базовый C++** (`--features cxx`, включён по умолчанию): `.cpp`/`.cc`/`.cxx`/`-x c++`, `-std=c++11..23`, `__cplusplus`, заголовки `<c*>` (`<cstdio>`, `<cstdint>` и др.), `extern "C"`, `namespace`, `using`, `class`, `new`/`delete`, `std::`, `bool`/`nullptr`/`noexcept`.
- **Препроцессор**: полноценный token-stream (`#if`/`#elif`, `__VA_ARGS__`/`__VA_OPT__`, `#`/`##`, `#embed`, `#pragma once`, `__has_include`/`__has_attribute`/`__has_builtin`, `-M`/`-MM`/`-MD`/`-MMD`, `-E -dM`).
- **Расширения**: GNU-builtins (`__builtin_expect`, `__builtin_constant_p`, `__builtin_object_size`, `__builtin_offsetof` и др.), расширенный inline asm (вкл. `.pushsection`/`.popsection`/`.previous`), x86 SSE/SSE2 интринсики и `vector_size`.
- **Оптимизатор и кодоген**: CFG IR-пайплайн (`src/ir.rs`, `src/ir_codegen.rs`, `src/ir_aarch64.rs`, `src/ir_riscv64.rs`) с полным SSA `mem2reg_ssa` (`Phi`), `inline_ir_calls`, делением на константу `magic_u32`/`magic_i32`, GVN, TBAA, const/copy prop, strength reduction, DSE, CSE, DCE, LICM, `CRUSTY_IR_STATS=1`, прямой генерацией машинного кода x86-64 (`src/ir_x86_emit.rs` с 256-битной AVX2-векторизацией циклов, без текстового `.s` round-trip), callee-saved GPR regalloc (`nregs`), frameless листовыми функциями, tail-call elimination, `f32_round` и `alloca` на **всех 7 целях**; FP regalloc (`nfregs` и `fconst_save`) на 6 применимых целях (кроме x87 `i386`); 80-битный `long double` (`f80`) на `x86_64` и `i386`; секции `.bss`/`.rodata` с `.type`/`.size` (`%` на ARM32).
- **Тулчейн**: встроенный ELF-ассемблер для всех 7 целей (вкл. x86 VEX/EVEX в `src/asm/x86_vex.rs` и GOT-релокации AArch64), полноценный DWARF v4 (`.debug_info`, `.debug_abbrev`, `.debug_line`, `.debug_aranges`) + `.eh_frame` для **всех 7 целей** (`-g`), встроенный статический линкер с нативным `--gc-sections` (`-nostdlib`), `-fPIC` на всех 7 целях, `-shared` на x86-64, Cargo feature-флаги для вырезания ненужных целей, плюс флаги ядра Linux (`-mno-sse`, `-mno-mmx`, `-mgeneral-regs-only`, `-mno-red-zone`, `-mcmodel=kernel`, `-fpatchable-function-entry`, `-r`, `-T`).
- **100% независимость от `libgcc`**: `__int128`, 64-битные `div`/`mod` на i386, `u64->f64` на ARM, деление `_Complex` и `_Decimal32/64/128` (`src/decimal_rt.rs`) реализованы напрямую — ноль рантайм-зависимостей от `libgcc`.

Подробности по ABI, препроцессору и ограничениям вынесены в [docs/DETAILS.md](docs/DETAILS.md).

## Тесты

- `cargo test --workspace --release`: 16 unit-тестов (15 в `crusty`, 1 в `crusty-cxx`).
- `bash tests/run_tests.sh`: 110 регрессий, 14 негативных, `-M`/`-MM`, `-shared`, mixed ABI, `-std=*`, 7 проверок ассемблирования, 3 freestanding-линковки, `-O0`/`-O2`.
- Для `ppc64le` генерация ELF64 ELFv2 объектника и статического бинарника проверена через `readelf` (на хосте нет `qemu-ppc64le`).

## Лицензия

ISC. См. `LICENSE`.
