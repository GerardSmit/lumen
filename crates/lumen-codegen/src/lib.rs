//! lumen-codegen: a target-neutral optimizing compiler backend.
//!
//! Pipeline: front end → [`builder`] (SSA IR, [`ir`]) → [`opt`] → lowering → register
//! allocation → machine code for x86-64, ARM64 or ARM32. The same SSA graph can instead
//! produce WebAssembly ([`wasm`]). LLVM code generation for the same IR is the crate `lumen-llvm`,
//! which depends on this one. [`interp`] runs IR directly and is the reference every later stage
//! is differentially tested against. See docs/lumen-vm.md and docs/ir-optimizer.md.

pub mod aarch64;
pub mod arm32;
pub mod aot_image;
pub mod atomics;
pub mod builder;
pub mod cfg;
pub mod divmagic;
pub mod eval;
pub mod ffi;
pub mod guard;
mod early;
mod held;
pub mod interp;
pub mod ir;
pub mod jitmem;
pub mod legalize;
pub mod licm;
pub mod machinst;
pub mod opt;
mod promote;
mod settle;
mod sweep;
mod told;
#[cfg(any(test, feature = "random"))]
pub mod random;
pub mod reducible;
pub mod regalloc;
pub mod target_codegen;
pub mod unroll;
mod unswitch;
pub mod unwind;
mod values;
pub mod verify;
pub mod version;
pub mod wasm;
pub mod x64;

pub use builder::{FunctionBuilder, Variable};
pub use ir::*;

#[cfg(test)]
mod tests;

#[cfg(all(test, any(target_arch = "aarch64", target_arch = "x86_64")))]
mod native_tests;
