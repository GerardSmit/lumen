//! Offsets native code reads and writes the interpreter's structures at, for direct calls and
//! returns: the thread's frame / handler / register stacks, call frames, closures, prototypes
//! and native frames. Fixed per language at compile time (`offset_of!`), except where the
//! standard library keeps a layout to itself (`Rc` and boxed slices), which is measured.

use std::mem::{offset_of, size_of};
use std::rc::Rc;

use super::{CallCell, Ctx, Frame as JFrame, ProtoJit, Slab, Tail};
use crate::bytecode::stack::Stack;
use crate::bytecode::thread::{Frame, Thread};
use crate::bytecode::{Captures, Closure, Lang, Proto};
use crate::exec::{Handler, JitFrame};

#[derive(Hash)]
pub(super) struct Layout {
    /// `thread::Frame`.
    pub frame_size: i32,
    pub f_closure: i32,
    pub f_func: i32,
    pub f_base: i32,
    pub f_extent: i32,
    pub f_pc: i32,
    pub f_nvarargs: i32,
    pub f_handlers: i32,
    pub f_want: i32,
    pub f_tails: i32,
    /// `Thread`.
    pub t_fptr: i32,
    pub t_flen: i32,
    pub t_fcap: i32,
    pub t_hlen: i32,
    pub t_hptr: i32,
    pub t_hcap: i32,
    /// `Handler`.
    pub h_size: i32,
    pub h_catch: i32,
    pub h_depth: i32,
    pub t_slen: i32,
    pub t_sptr: i32,
    pub t_send: i32,
    pub t_top: i32,
    pub t_limit: i32,
    pub t_jtop: i32,
    pub t_jend: i32,
    pub t_words_end: i32,
    pub t_tails: i32,
    pub t_attention: i32,
    pub t_raw: i32,
    pub t_poll_in: i32,
    pub ctx_th: i32,
    pub ctx_lang: i32,
    /// `Closure`: the prototype's `Rc` word and the upvalues' data pointer.
    pub cl_proto: i32,
    pub cl_upvals: i32,
    /// From an `Rc<Proto>` word to the prototype.
    pub rc_value: i32,
    pub p_nparams: i32,
    pub p_bind: i32,
    pub p_max_stack: i32,
    pub p_dentry: i32,
    pub p_revision: i32,
    pub p_dconsts: i32,
    pub p_words: i32,
    /// `ProtoJit::listed_at`, the size of one there, and where that has its entry.
    pub p_listed: i32,
    pub listed_size: i32,
    pub listed_entry: i32,
    /// `jit::Frame`.
    pub jf_size: i32,
    pub jf_exception: i32,
    pub jf_slots: i32,
    pub jf_consts: i32,
    pub jf_interp: i32,
    pub jf_resume: i32,
    pub jf_chunk: i32,
    pub jf_upvals: i32,
    pub jf_raised: i32,
    /// `CallCell`.
    pub c_key: i32,
    pub c_closure: i32,
    pub c_epoch: i32,
    pub c_words: i32,
}

/// Native code embeds these offsets. In particular, changing the selected
/// backends can change ProtoJit and hence the field offsets in a Proto.
/// Check this signature before rebinding any build-relative helper addresses.
pub(super) fn fingerprint<L: Lang>() -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hash = crate::bytecode::fingerprint::Fnv::default();
    std::any::type_name::<L>().hash(&mut hash);
    layout::<L>().hash(&mut hash);
    hash.finish()
}

/// From an `Rc<T>`'s word to its value, for `T` aligned as `A`.
pub(super) fn rc_value<A>() -> i32 {
    #[repr(C)]
    struct Probe<A>([A; 0], u8);
    let rc = Rc::new(Probe::<A>([], 0));
    // SAFETY: an `Rc` of a sized value is one pointer.
    let word: usize = unsafe { std::mem::transmute_copy(&rc) };
    (Rc::as_ptr(&rc) as usize - word) as i32
}

/// From the word of an `Rc` to its strong count, which every one has there; `None` if that is not found.
pub(super) fn rc_strong() -> Option<usize> {
    let rc = Rc::new(0usize);
    // SAFETY: an `Rc` of a sized value is one pointer, to words that go up to its value and beyond.
    let word: usize = unsafe { std::mem::transmute_copy(&rc) };
    let count = |at: usize| unsafe { ((word + at) as *const usize).read_volatile() };
    let more = (rc.clone(), rc.clone());
    let mut at = (0..Rc::as_ptr(&rc) as usize - word).step_by(size_of::<usize>()).filter(|&at| count(at) == 3);
    let found = at.next().filter(|_| at.next().is_none())?;
    drop(more);
    (count(found) == 1).then_some(found)
}

pub(super) fn layout<L: Lang>() -> Layout {
    let i = |x: usize| x as i32;
    let th_frames = offset_of!(Thread<L>, frames);
    let th_jit = offset_of!(Thread<L>, jit);
    let p_jit = offset_of!(Proto<L>, jit);
    let tail = offset_of!(JitFrame<L::Value, Ctx<L>, Proto<L>, Tail>, tail);
    Layout {
        frame_size: i(size_of::<Frame<L>>()),
        f_closure: i(offset_of!(Frame<L>, closure)),
        f_func: i(offset_of!(Frame<L>, func)),
        f_base: i(offset_of!(Frame<L>, base)),
        f_extent: i(offset_of!(Frame<L>, extent)),
        f_pc: i(offset_of!(Frame<L>, pc)),
        f_nvarargs: i(offset_of!(Frame<L>, nvarargs)),
        f_handlers: i(offset_of!(Frame<L>, handlers)),
        f_want: i(offset_of!(Frame<L>, want)),
        f_tails: i(offset_of!(Frame<L>, tails)),
        t_fptr: i(th_frames + offset_of!(Stack<Frame<L>>, ptr)),
        t_flen: i(th_frames + offset_of!(Stack<Frame<L>>, len)),
        t_fcap: i(th_frames + offset_of!(Stack<Frame<L>>, cap)),
        t_hlen: i(offset_of!(Thread<L>, handlers) + offset_of!(Stack<Handler>, len)),
        t_hptr: i(offset_of!(Thread<L>, handlers) + offset_of!(Stack<Handler>, ptr)),
        t_hcap: i(offset_of!(Thread<L>, handlers) + offset_of!(Stack<Handler>, cap)),
        h_size: i(size_of::<Handler>()),
        h_catch: i(offset_of!(Handler, catch_pc)),
        h_depth: i(offset_of!(Handler, stack_depth)),
        t_slen: i(offset_of!(Thread<L>, stack) + offset_of!(Stack<L::Value>, len)),
        t_sptr: i(offset_of!(Thread<L>, stack) + offset_of!(Stack<L::Value>, ptr)),
        t_send: i(offset_of!(Thread<L>, stack_end)),
        t_top: i(offset_of!(Thread<L>, top)),
        t_limit: i(offset_of!(Thread<L>, limit)),
        t_jtop: i(th_jit + offset_of!(Slab<L>, top)),
        t_jend: i(th_jit + offset_of!(Slab<L>, end)),
        t_words_end: i(th_jit + offset_of!(Slab<L>, words_end)),
        t_tails: i(th_jit + offset_of!(Slab<L>, tails)),
        t_attention: i(offset_of!(Thread<L>, attention)),
        t_raw: i(offset_of!(Thread<L>, raw)),
        t_poll_in: i(offset_of!(Thread<L>, poll_in)),
        ctx_th: i(offset_of!(Ctx<L>, th)),
        ctx_lang: i(offset_of!(Ctx<L>, lang)),
        cl_proto: i(offset_of!(Closure<L>, proto)),
        cl_upvals: i(offset_of!(Closure<L>, upvals) + Captures::<L::Value>::AT),
        rc_value: rc_value::<Proto<L>>(),
        p_nparams: i(offset_of!(Proto<L>, nparams)),
        p_bind: i(offset_of!(Proto<L>, bind)),
        p_max_stack: i(offset_of!(Proto<L>, max_stack)),
        p_dentry: i(p_jit + offset_of!(ProtoJit, dentry)),
        p_revision: i(p_jit + offset_of!(ProtoJit, revision)),
        p_dconsts: i(p_jit + offset_of!(ProtoJit, dconsts)),
        p_words: i(p_jit + offset_of!(ProtoJit, on_words) + offset_of!(super::WordCode, entry)),
        p_listed: i(p_jit + offset_of!(ProtoJit, listed_at)),
        listed_size: i(size_of::<super::WordCode>()),
        listed_entry: i(offset_of!(super::WordCode, entry)),
        jf_size: i(size_of::<JFrame<L>>()),
        jf_exception: i(offset_of!(JFrame<L>, exception)),
        jf_slots: i(offset_of!(JFrame<L>, slots)),
        jf_consts: i(offset_of!(JFrame<L>, consts)),
        jf_interp: i(offset_of!(JFrame<L>, interp)),
        jf_resume: i(offset_of!(JFrame<L>, resume)),
        jf_chunk: i(offset_of!(JFrame<L>, chunk)),
        jf_upvals: i(tail + offset_of!(Tail, upvals)),
        jf_raised: i(tail + offset_of!(Tail, raised)),
        c_key: i(offset_of!(CallCell<L>, key)),
        c_closure: i(offset_of!(CallCell<L>, closure)),
        c_epoch: i(offset_of!(CallCell<L>, epoch)),
        c_words: i(offset_of!(CallCell<L>, words)),
    }
}
