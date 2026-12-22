//! What a language asks of one prototype's native code, beyond the JIT's own tiering:
//!
//! - **Compile now** ([`Proto::request_native`]): native code at the next entry, compiled
//!   synchronously (also in `JitMode::Background`), as for Luau's `@native` / `--!native`.
//! - **Compile at load** ([`compile_now`]): native code before the first call, so that native
//!   callers call it directly from their first call on.
//! - **Parameter guards** ([`Proto::set_param_guards`]): at the pc-0 entry, parameter `i` must
//!   have a tag in mask `i` (0: any); otherwise the call runs in the interpreter from pc 0
//!   (an `EXIT_RESUME` before anything ran), with the interpreter's semantics.
//! - **Native caller** ([`Thread::native_caller`]): whether the innermost frame's native code
//!   is making the call (or running the extension op) in progress, for a host's `is_native()`.

use super::super::thread::Thread;
use super::super::{Lang, Proto};
use crate::exec::tier::{FS_CODE, FS_COMPILING, FS_DEAD};

/// Compile `p` now, synchronously, as a host compiling a module when it loads does: nothing is
/// known of the arguments but the parameter guards (a parameter guarded to numbers, integers or
/// booleans is assumed one). Whether `p` has native code.
pub fn compile_now<L: Lang>(lang: &mut L, p: &Proto<L>) -> bool {
    if !super::enabled(lang) {
        return false;
    }
    match p.tier.fstate.get() {
        FS_CODE => return true,
        FS_DEAD => return false,
        FS_COMPILING => _ = super::poll(p),
        _ => {}
    }
    if p.tier.fstate.get() != FS_COMPILING {
        let regs = entry_regs(p);
        let eager = p.native_hint.replace(true);
        super::compile_from(lang, p, None, &regs, None, &L::Value::default());
        p.native_hint.set(eager);
    }
    p.tier.fstate.get() == FS_CODE
}

/// Register values standing for what the parameter guards promise at entry (a parameter
/// guarded to numbers, integers or booleans is assumed one).
pub(super) fn entry_regs<L: Lang>(p: &Proto<L>) -> Vec<L::Value> {
    let spec = L::JIT.expect("jit spec");
    let masks = p.param_guards();
    (0..p.nparams as usize)
        .map(|i| match masks.get(i) {
            Some(&m) if m == 1 << spec.num_tag => L::from_num(0.0),
            Some(&m) if spec.int_tag.is_some_and(|t| m == 1 << t) => L::from_int(0),
            Some(&m) if m == 1 << <L::Value as crate::value::VmValue>::BOOL_TAG => L::from_bool(false),
            _ => L::Value::default(),
        })
        .collect()
}

/// Whether the JIT runs native code for `lang` (a backend, a spec, and a mode that is not off).
pub fn supported<L: Lang>(lang: &L) -> bool {
    super::enabled(lang)
}

impl<L: Lang> Thread<L> {
    /// Whether the innermost frame is running native code that is making the call in progress
    /// (a native it called asks), or running the extension op in progress (`Lang::ext`).
    pub fn native_caller(&self) -> bool {
        self.native_caller != 0 && self.native_caller as usize == self.frames.len()
    }
}

/// Mark the innermost frame as native code calling out; give the result to [`unmark`].
#[inline(always)]
pub(super) fn mark<L: Lang>(th: &mut Thread<L>) -> u32 {
    std::mem::replace(&mut th.native_caller, th.frames.len() as u32)
}

#[inline(always)]
pub(super) fn unmark<L: Lang>(th: &mut Thread<L>, prev: u32) {
    th.native_caller = prev;
}
