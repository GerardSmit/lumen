//! Lowering of Lumen IR for the dynamic tier (see [`crate::aot_abi::dynamic`]).
//!
//! The only input is an [`ir::Module`](crate::ir::Module). Every operation has one lowering, so
//! nothing here knows which language a program came from or how it was compiled.
mod body;
mod direct;
mod image;
mod program;
mod twin;

