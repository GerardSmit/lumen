//! Lowering of Lumen IR for the dynamic tier (see [`crate::aot_abi::dynamic`]).
//!
//! The only input is an [`ir::Module`](crate::ir::Module). Every operation has one lowering, so
//! nothing here knows which language a program came from or how it was compiled.
mod big;
mod births;
mod bits;
mod body;
mod captures;
mod direct;
mod helpers;
mod image;
mod native;
mod output;
mod patterns;
mod program;
mod regions;
mod twin;
mod whole;
#[cfg(test)]
pub(crate) use twin::is_twin;

