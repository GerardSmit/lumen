//! ECMA-335 metadata: the wrapper over `cildec` (PE, tables, heaps, signatures, IL bodies) and
//! our own resolution layer on top.
//!
//! `cildec` (MIT, zero dependencies, `no_std + alloc`, `forbid(unsafe_code)`, lazy and
//! borrowing) decodes; this module owns what a runtime needs beyond decoding:
//!
//! - [`assembly`]: one loaded assembly with name, member-range and signature lookups.
//! - [`resolve`]: the [`Universe`] of loaded assemblies, `AssemblyRef` resolution (application
//!   directory, then the installed shared framework), `TypeRef` resolution through nesting and
//!   type forwarders.
//! - [`sig`]: owned signatures ([`SigType`], [`MethodSignature`]).
//! - [`il`]: decoded method bodies with exception clauses ([`IlBody`]).

pub mod assembly;
pub(crate) mod attribute;
mod identity;
pub mod il;
pub mod objects;
pub mod resolve;
pub mod sig;

pub use assembly::{AsmId, Assembly, MemberRefInfo, TypeRefInfo};
pub use il::IlBody;
pub use resolve::{framework_dir as installed_framework_dir, DefRef, Universe};
pub use sig::{MethodSignature, SigType};
