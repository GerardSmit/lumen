//! C# for Lumen: .NET IL (as Roslyn emits it) on the shared VM core in `lumen-vm`. See
//! `docs/languages/csharp.md` for the design, the module boundaries and the status.

pub mod arith;
pub mod async_rt;
pub mod bind;
pub mod cli;
pub mod corelib;
pub mod crash;
pub mod delegates;
pub mod exceptions;
pub mod extops;
mod finalizers;
pub mod generics;
pub mod heap;
pub mod image;
#[cfg(feature = "jit")]
pub mod jit;
pub mod lang;
#[cfg(feature = "llvm")]
mod llvm;
pub mod metadata;
pub mod objects;
pub mod pinvoke;
pub mod runtime;
pub mod translate;
pub mod types;
pub mod value;
pub mod valuetypes;

pub use runtime::Runtime;
pub use value::Value;
