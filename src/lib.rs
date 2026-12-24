//! crusty library: lexer, preprocessor, parser, codegen and backends.
//! The `crusty` binary in `main.rs` is a thin driver over this API.

pub mod asm;
pub mod ast;
pub mod backend;
pub mod codegen;
pub mod cpp;
pub mod decimal_rt;
pub mod dynlink;
pub mod elf;
pub mod ir;
#[cfg(feature = "aarch64")]
pub mod ir_aarch64;
#[cfg(feature = "riscv64")]
pub mod ir_riscv64;
#[cfg(feature = "x86_64")]
pub mod ir_codegen;
#[cfg(feature = "x86_64")]
pub mod ir_x86_emit;
pub mod lexer;
pub mod link;
pub mod parser;
