//! The language-neutral VM core. Every Lumen language (JS in `lumen`, Python in `lumen-py`, Luau
//! in `lumen-luau`) builds on these pieces and keeps only its semantics: its `Value` enum, its
//! object payload, its bytecode and dispatch loop, and its builtins. See `docs/lumen-vm.md`.
//!
//! Without the default `runtime` feature, only the single-threaded object heap,
//! collectors and value packing are built. The embedding program supplies an allocator.

#![cfg_attr(not(feature = "runtime"), no_std)]
#![cfg_attr(
    all(not(feature = "runtime"), feature = "gc-fallible-init"),
    feature(allocator_api)
)]

extern crate alloc;
#[cfg(all(test, not(feature = "runtime")))]
#[macro_use]
extern crate std;

#[cfg(feature = "runtime")]
pub mod bytecode;
pub mod collect;
#[cfg(feature = "runtime")]
pub mod exec;
pub mod heap;
#[cfg(feature = "runtime")]
pub mod numeric;
#[cfg(feature = "runtime")]
pub mod string;
#[cfg(feature = "runtime")]
pub mod table;
pub mod value;

#[cfg(feature = "wasm-host")]
pub mod wasm_host;
