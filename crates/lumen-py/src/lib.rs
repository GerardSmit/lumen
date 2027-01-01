//! lumen-py: a from-scratch Python 3 implementation in Rust, std only.
//!
//! Pipeline: lexer (tokens, including INDENT/DEDENT), parser (`ast::Module`), compiler
//! (symbol tables then bytecode) and a stack VM with heap-allocated frames, so generators and
//! coroutines suspend by keeping their frame. Objects are reference counted (`lumen_vm` heap boxes), which gives
//! CPython-like deterministic finalization.

extern crate self as lumen_py;

mod access;
pub mod ast;
#[cfg(feature = "incremental")]
pub mod incremental;
pub mod bind;
pub mod builtins;
pub mod bytecode;
pub mod call;
pub mod cli;
pub mod codecs;
pub mod compile;
pub mod containers;
pub mod dict;
pub mod digits;
pub mod exc;
pub mod fmath;
pub mod frozen;
pub mod collect;
pub mod heap;
pub mod image;
pub mod import;
pub(crate) mod ir;
pub mod iter;
pub mod jump;
pub mod lexer;
pub mod limits;
pub mod num;
pub mod object;
pub mod saved;
pub mod ops;
pub mod parser;
pub mod platform;
pub mod pyint;
pub mod repr;
pub mod shared;
pub mod symtable;
pub mod syntax_error;
pub mod threads;
pub mod trace;
pub mod types;
pub mod unicode;
pub mod vm;
pub mod watch;
pub mod weak;

pub use cli::run_main;
/// The binding macros (see `lumen_bind`; the Python host is [`bind`]).
pub use lumen_bind::{class, methods, module, op, record};
pub use lumen_common::limits::InterruptHandle;
pub use parser::{parse, SyntaxError};
pub use platform::{MemFs, MemPlatform, Platform, StdPlatform};
pub use vm::{Interp, Output, ProcessOutput};
