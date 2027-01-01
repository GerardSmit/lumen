//! The bytecode section of a precompiled unit ([`crate::precompiled`]).
//!
//! Functions compile through Lumen IR when they run, so a blob stores no compiled code: a unit's
//! portable section is empty. A build without native support must reject a
//! native tail before any of the bundle's entry points can run.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::ast::Function;

type R<T> = Result<T, String>;

/// What a blob with bytecode must carry in its header (`layout_fp`).
pub(crate) const FINGERPRINT: u64 = 0x4c55_4d45_4e49_5231;

static COMPILES: AtomicU64 = AtomicU64::new(0);

/// Called on every run-time compile of a function.
#[inline]
pub(crate) fn note_compile() {
    COMPILES.fetch_add(1, Relaxed);
}

/// (compiles, chunks registered for on-demand decode, chunks decoded into a code cache,
/// compiler refusals attached) since the last [`reset_counters`].
pub(crate) fn counters() -> (u64, u64, u64, u64) {
    (COMPILES.load(Relaxed), 0, 0, 0)
}

pub(crate) fn reset_counters() {
    COMPILES.store(0, Relaxed);
}

/// What building a unit's bytecode section did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SectionStats {
    /// Functions in the unit.
    pub functions: usize,
    /// Functions whose chunk is in the section.
    pub chunks: usize,
    /// Functions that were refused (recorded, so run time does not retry).
    pub refused: usize,
    /// Functions that compiled but whose chunk the section could not carry.
    pub unserializable: usize,
}

/// The directive that marks a function as run-once.
pub const RUN_ONCE: &str = "lumen:run-once";

/// Whether `body` opens with the [`RUN_ONCE`] directive.
pub(crate) fn opens_run_once(body: &[crate::ast::Stmt]) -> bool {
    matches!(body.first(), Some(crate::ast::Stmt::Expr(crate::ast::Expr::Str(s))) if &**s == RUN_ONCE)
}

/// The (empty) bytecode section of a unit whose functions are `funcs`.
pub(crate) fn encode_unit(funcs: &[Rc<Function>]) -> (Vec<u8>, SectionStats) {
    (Vec::new(), SectionStats { functions: funcs.len(), ..SectionStats::default() })
}

#[cfg(not(feature = "jit"))]
pub(crate) fn require_portable(length: usize) -> R<()> {
    // The current layout fingerprint has no serialized portable chunks.
    // Any bytes following them require a native-capable loader.
    if length == 0 { Ok(()) } else { Err("native bytecode requires the jit feature".into()) }
}

/// Accept a unit's bytecode section. Nothing is registered: the functions compile when they run.
pub(crate) fn attach_unit(
    _section: impl Into<lumen_common::bytes::Bytes>,
    _ast: &Rc<crate::snapshot::SplitUnit>,
) -> R<()> {
    Ok(())
}

pub(crate) fn attach_now(_f: &Rc<Function>) {}

pub(crate) fn validate_unit(_ast: &Rc<crate::snapshot::SplitUnit>) -> R<()> {
    Ok(())
}

/// (chunks, refusals) of `funcs` found identical to a fresh compile.
pub(crate) fn verify_unit(_funcs: &[Rc<Function>]) -> R<(usize, usize)> {
    Ok((0, 0))
}

/// Precompiled chunks registered and not yet decoded (for the `LUMEN_MEM_STATS` report).
pub(crate) fn lazy_registered() -> usize {
    0
}
