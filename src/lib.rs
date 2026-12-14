//! crusty library: lexer, preprocessor, parser, codegen and backends.
//! The `crusty` binary in `main.rs` is a thin driver over this API.

pub mod ast;
pub mod backend;
pub mod codegen;
pub mod cpp;
pub mod lexer;
pub mod parser;
