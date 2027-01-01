//! The language-neutral VM core. Every Lumen language (JS in `lumen`, Python in `lumen-py`, Luau
//! in `lumen-luau`) builds on these pieces and keeps only its semantics: its `Value` enum, its
//! object payload, its bytecode and dispatch loop, and its builtins. See `docs/lumen-vm.md`.
//!
//! Without defaults, native programs can select initialization, traps and
//! math independently. The `heap` feature adds the single-threaded heap,
//! collectors and value packing. Its host supplies an allocator.

#![cfg_attr(not(feature = "hosted"), no_std)]
#![cfg_attr(
    all(not(feature = "hosted"), feature = "gc-fallible-init"),
    feature(allocator_api)
)]

#[cfg(feature = "alloc")]
#[cfg_attr(not(feature = "hosted"), allow(unused_imports), macro_use)]
extern crate alloc;
#[cfg(all(test, not(feature = "hosted")))]
#[cfg_attr(feature = "heap", macro_use)]
extern crate std;

pub mod kind;
#[cfg(feature = "aot-abi")]
pub mod aot_abi;
#[cfg(feature = "aot-managed")]
pub mod managed;
#[cfg(any(feature = "hosted", feature = "aot-init"))]
pub mod init;
#[cfg(feature = "aot-traps")]
pub mod traps;
#[cfg(feature = "aot-math")]
pub mod math;

#[cfg(any(feature = "hosted", feature = "portable-bytecode"))]
pub mod bytecode;
#[cfg(feature = "ir")]
pub mod ir;
#[cfg(feature = "heap")]
pub mod collect;
#[cfg(any(feature = "hosted", feature = "portable-coro"))]
pub mod exec;
#[cfg(feature = "hosted")]
pub mod footprint;
#[cfg(feature = "heap")]
pub mod heap;
#[cfg(any(feature = "hosted", feature = "aot-math", feature = "aot-dynamic-base"))]
pub mod numeric;
#[cfg(feature = "hosted")]
pub mod saved;
#[cfg(feature = "portable-string")]
pub mod string;
#[cfg(feature = "portable-table")]
pub mod table;
#[cfg(feature = "heap")]
pub mod value;

#[cfg(feature = "wasm-host")]
pub mod wasm_host;
