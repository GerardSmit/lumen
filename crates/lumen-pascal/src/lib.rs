//! Pascal Script (the language of RemObjects Pascal Script) for Lumen. The front end (lexer,
//! parser, type checker, compiler) lives here; the runtime is built on the shared VM core in
//! `lumen-vm`. Programs, their events and the host functions they call are described in
//! `docs/languages/pascal.md`.

pub mod ast;
pub mod bind;
pub mod cli;
pub mod compile;
#[cfg(feature = "aot-dynamic")]
pub mod dynamic;
pub mod env;
pub mod error;
pub mod extops;
pub mod lang;
pub mod lexer;
pub mod obj;
pub mod ops;
pub mod parser;
pub mod runtime;
pub mod source;
pub mod system;
pub mod types;
pub mod value;

pub use error::CompileError;
pub use runtime::{Options, Runtime};
pub use value::Value;
