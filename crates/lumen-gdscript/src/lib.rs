//! GDScript (Godot 4.x's scripting language) for Lumen, standalone: no Godot engine. The front
//! end (lexer, parser, AST, analyzer) lives here; the runtime is built on the shared VM core in
//! `lumen-vm` (see `docs/languages/gdscript.md`).

pub mod ast;
pub mod bind;
pub mod builtins;
pub mod class;
pub mod cli;
#[cfg(feature = "aot-dynamic")]
pub mod dynamic;
pub mod compile;
pub mod format;
pub mod host;
pub mod image;
pub mod lang;
pub mod lexer;
mod math;
pub mod obj;
pub mod ops;
pub mod parser;
pub mod runtime;
pub mod types;
pub mod value;

pub use runtime::Runtime;
pub use value::Value;
