//! crusty library: lexer, preprocessor, parser, codegen and backends.
//! The `crusty` binary in `main.rs` is a thin driver over this API.

pub mod asm;
pub mod ast;
pub mod backend;
pub mod codegen;
pub mod cpp;
#[cfg(feature = "decimal")]
pub mod decimal_rt;
#[cfg(feature = "dynlink")]
pub mod dynlink;
pub mod elf;
pub mod f128_rt;
pub mod ir;
#[cfg(feature = "aarch64")]
pub mod ir_aarch64;
#[cfg(feature = "arm")]
pub mod ir_arm;
#[cfg(feature = "x86_64")]
pub mod ir_codegen;
#[cfg(any(
    feature = "aarch64",
    feature = "riscv64",
    feature = "arm",
    feature = "i386",
    feature = "loongarch64",
    feature = "ppc64le"
))]
pub mod ir_direct;
#[cfg(feature = "i386")]
pub mod ir_i386;
#[cfg(feature = "loongarch64")]
pub mod ir_loongarch64;
#[cfg(feature = "ppc64le")]
pub mod ir_ppc64le;
#[cfg(feature = "riscv64")]
pub mod ir_riscv64;
#[cfg(feature = "x86_64")]
pub mod ir_x86_emit;
pub mod lexer;
pub mod link;
pub mod lto_pgo;
pub mod parser;
pub mod sanitize_rt;
