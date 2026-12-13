//! The base class library surface.
//!
//! The framework is `System.Private.CoreLib` (and the rest of the shared framework) loaded
//! unmodified; its IL runs on the VM. What the VM must supply is in [`natives`]: the FCalls, QCalls
//! and `libSystem.Native` P/Invokes, declared once with `lumen_bind` attributes. [`framework`]
//! finds the framework to load and [`bootstrap`] prepares the managed runtime before `Main`.
//! `legacy` is the P0 `Console` table, a fallback for as long as CoreLib's own `Console` cannot
//! run on the VM.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::heap::NativeEntry;

pub mod bootstrap;
mod format;
pub mod framework;
pub mod hash;
pub mod icalls_inventory;
mod legacy;
pub mod math;
pub mod mem;
pub mod natives;
pub mod resources;
pub mod objects;
pub mod span;
pub mod sysnative;
pub mod text;

pub use format::{format_r4, format_r8};
pub use natives::exit_code;

static LEGACY_CONSOLE: AtomicBool = AtomicBool::new(false);

/// Whether the P0 `Console` natives override the framework's `Console`.
pub fn legacy_console() -> bool {
    LEGACY_CONSOLE.load(Ordering::Relaxed) || std::env::var_os("LUMEN_CIL_LEGACY_CONSOLE").is_some()
}

pub fn set_legacy_console(on: bool) {
    LEGACY_CONSOLE.store(on, Ordering::Relaxed);
}

/// The native that replaces the framework method `key` (`Namespace.Type::name(params)`), if one
/// overrides it. Methods the framework implements as internal calls are not here: they resolve
/// through [`natives`].
pub fn lookup(key: &str) -> Option<NativeEntry> {
    legacy_console().then(|| legacy::lookup(key)).flatten().or_else(|| objects::lookup(key)).or_else(|| crate::exceptions::lookup(key))
}

/// The native that replaces the virtual framework method `key`; it is reached only through a
/// vtable or an interface map, never bound at a call site.
pub fn replacement(key: &str) -> Option<NativeEntry> {
    objects::replacement(key)
}