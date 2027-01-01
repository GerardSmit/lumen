//! Luau for Lumen. The front end (lexer, parser with name resolution, AST) lives here; the
//! runtime is built on the shared VM core in `lumen-vm` (see `docs/lumen-vm.md`).

pub mod ast;
#[cfg(feature = "incremental")]
pub mod incremental;
pub mod compile;
pub mod debugger;
pub mod extops;
pub mod image;
pub mod lexer;
pub mod parser;
pub mod shape;

pub mod bind;
pub mod class;
pub mod cli;
pub mod error;
pub mod lang;
pub mod number;
pub mod obj;
pub mod ops;
pub mod runtime;
mod saved;
pub mod script;
pub mod stdlib;
mod steps;
pub mod table;
mod memory;
mod texts;
pub mod value;
use lumen_common::work;
pub mod yieldable;

pub mod ir;
#[cfg(feature = "aot-dynamic")]
pub use ir::compile_dynamic;
pub use error::{LResult, LuauError};
pub use runtime::{LuauCtx, Runtime};
pub use script::{Progress, Script};
pub use value::Value;
