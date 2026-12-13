//! Generics (P1-4): instantiation of generic types and methods (shared code with a runtime
//! dictionary for reference types, specialised code for value types), constraints, generic
//! virtual methods, static abstract interface members. Extension-op range: 208..=223.
//!
//! P0 hooks: `TypeDesc::{generic_def, generic_args, generic_params}`, `TypeKind::GenericParam`,
//! `SigType::{Var, MVar, GenericInst}`, and `TypeSystem::resolve_callee` (which rejects
//! `MethodSpec`).
