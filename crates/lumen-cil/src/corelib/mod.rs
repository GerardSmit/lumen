//! Base class library support for `System.Private.CoreLib`: thin adapters from CoreLib's internal
//! calls onto the shared cores in `lumen-common` and `lumen-os`.
//!
//! These files are not wired into a crate yet: `lumen-cil` has no `Cargo.toml` until the foundation
//! lands. They need `lumen-common`, `lumen-os`, `libm` and `web-time` as dependencies, and
//! `pub mod math; pub mod span; pub mod hash; pub mod text; pub mod sysnative;` in this module.
