//! Luau for Lumen. The front end (lexer, parser with name resolution, AST) lives here; the
//! runtime is built on the shared VM core in `lumen-vm` (see `docs/lumen-vm.md`).

pub mod ast;
pub mod lexer;
pub mod parser;
