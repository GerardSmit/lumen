//! A thread of execution: one register stack shared by all its frames (a callee's registers
//! start right after its arguments, so a call copies nothing), the call-frame stack, the handler
//! stack, and the coroutine transfer state. A coroutine is a whole parked `Thread`.

#[cfg(feature = "jit")]
use super::jit::{self, Outcome};
use super::run::{dispatch, eager, enter, enter_quick, enter_varargs, native_sync, pass_on, ret_move, write_callee, Exit};
#[cfg(feature = "jit")]
use super::run::{builtin, InPlace, finish_native, note_tail, other, pop_return};
use super::{Closure, Lang, NativeCall, NativeRet, CallOther, Callee, Proto, VmError};
use super::operator::Aside;
use super::stack::Stack;
use super::step;
use lumen_common::work::Requests;

use crate::exec::attention::Running;
use crate::exec::{depth_ceiling, Body, Coroutine, Delivery, FramePool, Handler, Resume, Suspend};

/// Frame depth limit of a new thread.
pub const DEFAULT_MAX_DEPTH: u32 = 200_000;

/// One active call of a bytecode function.
pub struct Frame<L: Lang> {
    /// Kept alive by the value in slot `func` (or, for a tail call, the value moved there).
    pub(super) closure: *const Closure<L>,
    /// The callee's slot: results go here.
    pub(super) func: u32,
    /// Register 0.
    pub(super) base: u32,
    /// `base + max_stack`.
    pub(super) extent: u32,
    /// The next instruction while the frame is not innermost (or suspended).
    pub(super) pc: u32,
    pub(super) nvarargs: u32,
    /// The handler stack's length at entry.
    pub(super) handlers: u32,
    /// Results the caller wants (`-1`: all, below that: see [`operator`](super::operator)).
    pub(super) want: i32,
    /// Calls in tail position that the frames below wait for (see [`Lang::TAIL_NEST`]).
    pub(super) tails: u32,
}

impl<L: Lang> Clone for Frame<L> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<L: Lang> Copy for Frame<L> {}

impl<L: Lang> Frame<L> {
    #[inline(always)]
    pub(super) fn proto<'a>(&self) -> &'a Proto<L> {
        // SAFETY: the closure lives while the frame does (see `closure`).
        unsafe { &(*self.closure).proto }
    }
}

/// A frame as stack walkers see it.
pub struct FrameInfo<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    /// The function the frame runs.
    pub closure: &'a Closure<L>,
    /// The slot holding the function value.
    pub func: usize,
    /// The frame's register 0 (absolute slot).
    pub base: usize,
    /// The instruction it runs (for callers: their call instruction).
    pub pc: usize,
    /// The length of [`Thread::handler_stack`] when the frame was entered: the frame owns the
    /// handlers from this index up to the next inner frame's.
    pub handlers: usize,
}

impl<L: Lang> FrameInfo<'_, L> {
    pub fn line(&self) -> u32 {
        self.proto.line_at(self.pc)
    }
}

/// The results of a [`call`]: `n` values at slots `start..start + n`, until
/// [`Thread::pop_rets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rets {
    pub start: usize,
    pub n: usize,
}

/// Words of [`Thread::raw`]: the most arguments native code passes to a native directly.
#[cfg(feature = "jit")]
pub(super) const RAW_WORDS: usize = lumen_common::native::raw::MOST;

/// See the module docs. Every slot below `stack.len()` holds a valid value; dead slots hold
/// `Default` (cleared when a frame returns or unwinds, so refcounted objects die on time).
pub struct Thread<L: Lang> {
    pub(super) stack: Stack<L::Value>,
    /// Past the last slot of `stack`.
    pub(super) stack_end: *const L::Value,
    /// End of the values of a multi-result op (`B == 0` / `C == 0`), and the push point of a
    /// native's results. Always `<= stack.len()`.
    pub(super) top: usize,
    /// Natives and slow hooks may not lower `top` or write below this.
    pub(super) floor: usize,
    pub(super) frames: Stack<Frame<L>>,
    pub(super) handlers: Stack<Handler>,
    /// The yielded / returned values after the first, of the last suspension or completion.
    pub(super) out: Vec<L::Value>,
    /// Extra resume values after the one in `Resume::Next`.
    pub(super) extra: Vec<L::Value>,
    /// Where the elements of a list go that a call passes on ([`Lang::passed_list`]). Empty in between.
    pub(super) passed: Vec<L::Value>,
    /// The results of a native that ran in place ([`Lang::native_leaf_all`]). Empty in between.
    pub(super) several: Vec<L::Value>,
    /// Where resume values land: `(slot, want)`.
    pub(super) resume: Option<(usize, i32)>,
    /// Dispatch loops running on this thread.
    pub(super) nest: u32,
    /// Those of them that run the function of an operator ([`in_operator`](super::in_operator)).
    pub(super) operators: u32,
    /// The frames that such a loop took off to suspend the thread, until the loop below has them.
    pub(super) aside: Option<Box<Aside<L>>>,
    /// The thread was suspended so: one of its frames may be that of an operator's function.
    pub(super) finishing: bool,
    pub(super) limit: u32,
    pub(super) max_depth: u32,
    pub(super) yieldable: bool,
    /// What resumed the thread copes with a pause at a poll.
    pub(super) pausable: bool,
    /// It was to pause at its last poll, but could not.
    pub(super) late: bool,
    /// Frames of native code called directly from native code.
    #[cfg(feature = "jit")]
    pub(super) jit: jit::Slab<L>,
    /// `frames.len()` while the innermost frame's native code makes a call (0: none; see
    /// `Thread::native_caller`).
    #[cfg(feature = "jit")]
    pub(super) native_caller: u32,
    /// Poll requests (`debug::attn` bits), shared with the JIT's backedge poll.
    pub(super) attention: Requests,
    /// Where native code passes words to a native, and gets one back (`Lang::raw_entry`).
    #[cfg(feature = "jit")]
    pub(super) raw: [u64; RAW_WORDS],
    /// Calls and loop turns left before the next safepoint (see `ticks`).
    pub(super) poll_in: i32,
    /// What `poll_in` was after the last one.
    pub(super) poll_every: i32,
    /// Ticks of work since then that `poll_in` does not count ([`lumen_common::work`]).
    pub(super) worked: u32,
    /// The first frame the innermost running dispatch loop owns (frames below belong to outer
    /// loops, which hold their instruction pointers).
    pub(super) loop_stop: u32,
    pub(super) debug: super::debug::ThreadDebug,
    /// Frames that [`Op::Raise`](super::Op::Raise) moved up: the depth of each and by how much.
    pub(super) raised: Vec<(u32, u32)>,
}

impl<L: Lang> Default for Thread<L> {
    fn default() -> Self {
        Self::from_buffers(Vec::new(), Vec::new())
    }
}

impl<L: Lang> Thread<L> {
    pub fn new() -> Self {
        Self::default()
    }

    /// A thread on buffers recycled from `pool`.
    pub fn with_pool(pool: &mut FramePool<L::Value>) -> Self {
        let (stack, out) = pool.take();
        Self::from_buffers(stack, out)
    }

    pub(super) fn from_buffers(stack: Vec<L::Value>, out: Vec<L::Value>) -> Self {
        Thread {
            stack_end: stack.as_ptr_range().end,
            stack: Stack::from_vec(stack),
            top: 0,
            floor: 0,
            frames: Stack::new(),
            handlers: Stack::new(),
            out,
            extra: Vec::new(),
            passed: Vec::new(),
            several: Vec::new(),
            resume: None,
            nest: 0,
            operators: 0,
            aside: None,
            finishing: false,
            limit: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            yieldable: false,
            pausable: true,
            late: false,
            #[cfg(feature = "jit")]
            jit: jit::Slab::default(),
            #[cfg(feature = "jit")]
            native_caller: 0,
            attention: Requests::default(),
            #[cfg(feature = "jit")]
            raw: [0; RAW_WORDS],
            poll_in: crate::exec::tier::ENTRY_BUDGET,
            poll_every: crate::exec::tier::ENTRY_BUDGET,
            worked: 0,
            loop_stop: 0,
            debug: Default::default(),
            raised: Vec::new(),
        }
    }

    /// Give the buffers back to `pool`.
    pub fn release(self, pool: &mut FramePool<L::Value>) {
        let Thread { stack, out, .. } = self;
        pool.give(stack.into_vec(), out);
    }

    pub fn set_max_depth(&mut self, max: u32) {
        self.max_depth = max;
        self.limit = 0;
    }

    /// Whether `Yield` may suspend this thread (coroutine threads).
    pub fn set_yieldable(&mut self, on: bool) {
        self.yieldable = on;
    }

    /// Whether `Yield` may suspend this thread.
    pub fn yieldable(&self) -> bool {
        self.yieldable
    }

    /// Whether [`Thread::yield_at_poll`] may pause this thread, if it is yieldable (true by default).
    pub fn set_pausable(&mut self, on: bool) {
        self.pausable = on;
    }

    /// See [`Thread::set_pausable`].
    pub fn pausable(&self) -> bool {
        self.pausable
    }

    /// Whether the thread could pause at a poll now.
    pub fn can_pause(&self) -> bool {
        L::YIELD_AT_POLL && self.pausable && self.may_suspend()
    }

    /// Whether the suspended thread paused at a poll: it takes no values when it is resumed.
    pub fn paused(&self) -> bool {
        self.nest == 0 && self.resume.is_none() && !self.frames.is_empty() && !self.suspended_in_debugger()
    }

    /// Request a register-transparent pause at the current language poll.
    /// A synchronous callback of a native may have borrowed the caller's
    /// stack and must run to completion.
    #[inline]
    pub fn yield_at_poll(&mut self) -> bool {
        if self.can_pause() {
            self.attention.add(super::debug::attn::YIELD);
            true
        } else {
            false
        }
    }

    #[inline(always)]
    pub(super) fn yield_pending(&self) -> bool {
        L::YIELD_AT_POLL && self.attention.get() & super::debug::attn::YIELD != 0 && self.may_suspend()
    }

    /// Dispatch loops running on this thread (a yield only suspends from the outermost, or from one
    /// that runs for an operator of the one below: [`Thread::may_suspend`]).
    pub fn nest(&self) -> u32 {
        self.nest
    }

    /// A dispatch loop that ran inside another one ended.
    #[inline(always)]
    pub(super) fn loop_ended(&mut self) {
        self.nest -= 1;
        if L::YIELD_AT_POLL && self.late {
            // The thread may be able to pause now, and what it runs here may be too short for a poll of its own.
            self.late = false;
            self.attention.add(super::debug::attn::POLL);
        }
    }

    /// Active frames.
    #[inline]
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Whether a dispatch loop runs on the thread.
    pub fn running(&self) -> bool {
        self.nest != 0
    }

    /// The frames, innermost first.
    pub fn frames(&self) -> impl Iterator<Item = FrameInfo<'_, L>> + '_ {
        self.frames.iter().rev().enumerate().map(move |(i, f)| FrameInfo {
            proto: f.proto(),
            // SAFETY: the closure lives while the frame does.
            closure: unsafe { &*f.closure },
            func: f.func as usize,
            base: f.base as usize,
            pc: if i == 0 && self.nest != 0 {
                f.pc as usize
            } else {
                (f.pc as usize).saturating_sub(1)
            },
            handlers: f.handlers as usize,
        })
    }

    /// Every active handler of the thread, outermost first (each frame's are above the
    /// previous frame's; [`FrameInfo::handlers`] says where a frame's start).
    pub fn handler_stack(&self) -> &[Handler] {
        &self.handlers
    }

    /// The handler a throw would reach first: the frame owning it (0 = innermost, as in
    /// [`frames`](Self::frames)) and its index among that frame's handlers (0 = outermost).
    pub fn catcher(&self) -> Option<(usize, usize)> {
        let h = self.handlers.len().checked_sub(1)?;
        let (i, f) = self.frames.iter().rev().enumerate().find(|(_, f)| (f.handlers as usize) <= h)?;
        Some((i, h - f.handlers as usize))
    }

    #[inline(always)]
    pub(super) fn ensure(&mut self, len: usize) {
        if self.stack.len() < len {
            self.grow(len);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, len: usize) {
        let n = len.max(self.stack.len() * 2).max(64);
        crate::footprint::count(n * size_of::<L::Value>());
        self.stack.resize_with(n, Default::default);
        self.stack_end = self.stack.as_ptr_range().end;
    }

    /// Reset the slots above the top to the default value. Called from a native, they are dead
    /// (the caller's temporaries past the call window); a collector run then no longer sees
    /// the objects they held.
    pub fn clear_above_top(&mut self) {
        self.clear(self.top, self.stack.len());
    }

    /// How many slots the stack has.
    pub fn slots(&self) -> usize {
        self.stack.len()
    }

    /// The bytes of its stacks. What the values on them hold is not in there.
    pub fn bytes(&self) -> usize {
        use crate::footprint::block;
        let values = self.stack.len() + self.out.capacity() + self.extra.capacity() + self.passed.capacity();
        #[cfg(feature = "jit")]
        let space = self.jit.bytes();
        #[cfg(not(feature = "jit"))]
        let space = 0;
        size_of::<Self>()
            + space
            + block(values * size_of::<L::Value>())
            + block(self.frames.cap * size_of::<Frame<L>>())
            + block(self.handlers.cap * size_of::<Handler>())
    }

    /// The values it holds, those of dead slots included.
    pub fn held(&self) -> impl Iterator<Item = &L::Value> {
        self.stack.iter().chain(&self.out).chain(&self.extra).chain(&self.passed)
    }

    /// Slot `i` (any slot below the stack length).
    pub fn slot(&self, i: usize) -> &L::Value {
        &self.stack[i]
    }

    /// The instruction that the innermost frame is past calls `c`, though it is no call.
    #[cfg(feature = "jit")]
    pub fn note_callee(&self, c: &Closure<L>) {
        if let Some(f) = self.frames.last().filter(|_| L::CALL_FEEDBACK) {
            f.proto().jit.note_callee::<L>((f.pc as usize).saturating_sub(1), &c.proto);
        }
    }

    /// The instruction that the innermost frame is past called the native `f`, though it is no call.
    #[cfg(feature = "jit")]
    pub fn note_native(&self, lang: &L, f: &L::Value) {
        if let Some(frame) = self.frames.last().filter(|_| L::CALL_FEEDBACK) {
            frame.proto().jit.note_use::<L>((frame.pc as usize).saturating_sub(1), lang, f, None);
        }
    }

    /// The native that the innermost frame is past calling, one of [`Lang::each_call`] or [`Lang::body_call`], had `f` do its
    /// work for a callback of `of`. `f` does the same for any call of it that has a receiver of the
    /// kind [`Lang::JIT_EACH`] takes: it gets the native's arguments and then the receiver, and shows as
    /// the native where a program can see it. For one of [`Lang::body_call`] it does the same for any call with as many
    /// arguments, and gets the native itself behind them. It stays for as long as something refers to it.
    #[cfg(feature = "jit")]
    pub fn note_stand_in(&self, f: &L::Value, of: &std::rc::Rc<Proto<L>>) {
        if let Some(frame) = self.frames.last().filter(|_| L::CALL_FEEDBACK) {
            frame.proto().jit.note_stand_in::<L>((frame.pc as usize).saturating_sub(1), Some(f), of);
        }
    }

    /// The call created a suspension of `of`, without entering it. Keep this
    /// separate from ordinary callees, whose code runs at the call itself.
    #[cfg(feature = "jit")]
    pub fn note_suspended(&self, of: &std::rc::Rc<Proto<L>>) {
        if let Some(frame) = self.frames.last().filter(|_| L::CALL_FEEDBACK) {
            frame.proto().jit.note_stand_in::<L>((frame.pc as usize).saturating_sub(1), None, of);
        }
    }

    /// The arguments of a native call.
    pub fn args(&self, call: &NativeCall) -> &[L::Value] {
        &self.stack[call.first()..call.first() + call.nargs]
    }

    /// Argument `i` of a native call.
    pub fn arg(&self, call: &NativeCall, i: usize) -> Option<&L::Value> {
        self.args(call).get(i)
    }

    #[inline]
    pub fn top(&self) -> usize {
        self.top
    }

    /// Push a value (a native's result).
    #[inline]
    pub fn push(&mut self, v: L::Value) {
        self.ensure(self.top + 1);
        self.stack[self.top] = v;
        self.top += 1;
    }

    /// Push all `values` (what a native gave), which is empty then.
    pub fn push_all(&mut self, values: &mut Vec<L::Value>) {
        let n = values.len();
        self.ensure(self.top + n);
        // SAFETY: the slots are in the stack; the values were moved there when they are forgotten.
        unsafe {
            let to = self.stack.as_mut_ptr().add(self.top);
            for i in 0..n {
                step::put_from::<L>(to.add(i), values.as_ptr().add(i));
            }
            values.set_len(0);
        }
        self.top += n;
    }

    /// Move the values of the slots `i..i + n` to the end of `out`.
    pub fn take_slots(&mut self, i: usize, n: usize, out: &mut Vec<L::Value>) {
        out.reserve(n);
        for slot in &mut self.stack[i..i + n] {
            // SAFETY: the slot holds a value.
            crate::value::push(out, unsafe { crate::value::take_words(slot) });
        }
    }

    /// Lower (clearing the dropped slots) or raise the top. Panics below the current floor
    /// (the native's arguments or the running frame's registers).
    pub fn set_top(&mut self, n: usize) {
        assert!(n >= self.floor, "set_top below the frame floor");
        if n < self.top {
            self.clear(n, self.top);
        } else {
            self.ensure(n);
        }
        self.top = n;
    }

    /// Retarget the call in progress ([`Lang::call_other`] returning [`CallOther::Retry`]).
    pub fn set_callee(&mut self, call: &NativeCall, v: L::Value) {
        assert_eq!(call.first(), self.floor, "set_callee outside its call");
        self.stack[call.func] = v;
    }

    /// Overwrite slot `i` at or above the floor.
    pub fn set_slot(&mut self, i: usize, v: L::Value) {
        assert!(i >= self.floor, "set_slot below the frame floor");
        self.ensure(i + 1);
        self.stack[i] = v;
    }

    /// Slots `lo..hi` whatever the floor: the registers of a frame a frame hook
    /// ([`Lang::frame_enter`] / [`Lang::frame_leave`]) or [`Lang::next_value`] works on.
    pub fn window_mut(&mut self, lo: usize, hi: usize) -> &mut [L::Value] {
        self.ensure(hi);
        &mut self.stack[lo..hi]
    }

    /// The function value of the innermost frame's call and its register 0.
    pub fn frame_func_base(&self) -> Option<(usize, usize)> {
        self.frames.last().map(|f| (f.func as usize, f.base as usize))
    }

    /// The function that runs: that of the innermost frame. It is right below register 0 too, unless the
    /// function takes any number of arguments.
    #[inline(always)]
    pub(super) fn running_function(&self) -> &L::Value {
        let f = self.frames.last().expect("a frame");
        &self.stack[f.func as usize]
    }

    /// Additional storage retained by a fixed-argument tail transfer.
    /// A variadic frame can also have a gap below its register window.
    #[inline]
    pub fn tail_owner(&self) -> Option<&L::Value> {
        let f = self.frames.last()?;
        (f.base == f.func + 3 && !f.proto().vararg).then(|| &self.stack[f.func as usize + 1])
    }

    /// Take the value of register `r` of the innermost frame, leaving the empty value: a slow
    /// hook releasing the frame's own reference to an operand it holds a copy of, so that copy
    /// is the only one (Python's `s += x` growing a string in place).
    pub fn take_reg(&mut self, r: usize) -> L::Value {
        let base = self.frames.last().expect("a frame").base as usize;
        std::mem::take(&mut self.stack[base + r])
    }

    /// Re-roots the innermost frame's handler stack: keeps its `keep` outermost handlers and
    /// pushes `push` (catch pc, exception register) after them, outermost first. For a
    /// debugger moving a frame into or out of `try` blocks (Python's `f_lineno` jumps).
    pub fn reset_top_handlers(&mut self, keep: usize, push: &[(usize, usize)]) {
        let Some(f) = self.frames.last() else { return };
        let (own, base) = (f.handlers as usize, f.base as usize);
        self.handlers.truncate(own + keep.min(self.handlers.len() - own));
        for &(catch_pc, reg) in push {
            self.handlers.push(Handler { catch_pc, stack_depth: base + reg });
        }
    }

    /// Slots `i..i + n` at or above the floor, in place (an extension op working on its
    /// frame's registers). Grows the stack to cover them.
    pub fn slots_mut(&mut self, i: usize, n: usize) -> &mut [L::Value] {
        assert!(i >= self.floor, "slots_mut below the frame floor");
        self.ensure(i + n);
        &mut self.stack[i..i + n]
    }

    /// The values of a [`call`].
    pub fn rets(&self, r: Rets) -> &[L::Value] {
        &self.stack[r.start..r.start + r.n]
    }

    /// Drop the values of a [`call`].
    pub fn pop_rets(&mut self, r: Rets) {
        self.set_top(r.start);
    }

    /// The yielded or returned values after the first, of the last suspension or completion.
    pub fn out(&self) -> &[L::Value] {
        &self.out
    }

    pub fn take_out(&mut self) -> Vec<L::Value> {
        std::mem::take(&mut self.out)
    }

    /// Resume values after the first, delivered with the next `Resume::Next`.
    pub fn extra_mut(&mut self) -> &mut Vec<L::Value> {
        &mut self.extra
    }

    /// Where a reentrant call puts its window: above everything live.
    pub(super) fn call_base(&self) -> usize {
        let ext = self.frames.last().map_or(0, |f| f.extent as usize);
        self.top.max(self.floor).max(ext)
    }

    /// Set up a call of `f` as the thread's base frame without running it (a coroutine body).
    pub fn prepare(&mut self, lang: &mut L, f: L::Value, args: &[L::Value]) -> Result<(), L::Value> {
        assert!(self.frames.is_empty() && self.nest == 0, "prepare on a busy thread");
        self.ensure(1 + args.len());
        self.stack[0] = f;
        for (i, a) in args.iter().enumerate() {
            self.stack[1 + i] = a.clone();
        }
        self.top = 1 + args.len();
        let c = match L::callee(&self.stack[0]) {
            Callee::Closure(c) => c as *const Closure<L>,
            _ => {
                let f = self.stack[0].clone();
                self.set_top(0);
                return Err(lang.vm_error(VmError::NotCallable(&f)));
            }
        };
        // SAFETY: `c` is the closure in slot 0, which the frame keeps. A coroutine body starts
        // interpreted.
        unsafe { enter(lang, self, c, 0, args.len(), -1) }.map(|_| ())
    }


    /// Put register 0 of the innermost frame back where its entry placed it, when a throw left it
    /// raised, and forget raises of frames that are gone.
    pub(super) fn settle(&mut self) {
        let depth = self.frames.len() as u32;
        while let Some(&(at, by)) = self.raised.last() {
            if at < depth {
                break;
            }
            self.raised.pop();
            if at == depth {
                if let Some(f) = self.frames.last_mut() {
                    f.base -= by;
                }
            }
        }
    }

    /// Drop frames, handlers and values (a coroutine that will not run again).
    pub fn reset(&mut self) {
        // The slots behind what the outermost function returned are dead, where nothing passes arguments on
        // that a function does not read.
        let used = if self.frames.is_empty() && !L::FRAME_HOOKS { self.top } else { self.stack.len() };
        self.frames.clear();
        self.handlers.clear();
        self.raised.clear();
        self.clear(0, used);
        debug_assert!(self.stack.iter().all(L::trivial), "a counted value in a dead slot");
        self.top = 0;
        self.floor = 0;
        self.attention.remove(super::debug::attn::YIELD);
        self.resume = None;
        self.finishing = false;
        #[cfg(feature = "jit")]
        {
            self.jit.parked_yield = false;
        }
        self.out.clear();
        self.extra.clear();
    }

    /// Make a thread that does not run, or not any more, one that runs another coroutine on the memory it has.
    pub fn renew(&mut self) {
        self.reset();
        self.attention.remove(u32::MAX);
        self.debug = Default::default();
    }

    /// Clear slots `lo..hi`.
    #[inline(always)]
    pub(super) fn clear(&mut self, lo: usize, hi: usize) {
        if lo < hi {
            step::clear_values::<L>(&mut self.stack[lo..hi]);
        }
    }

    /// Pop the innermost frame, clearing its window and handlers (unwinding), after the
    /// language's [`Lang::frame_leave`].
    pub(super) fn pop_frame(&mut self, lang: &mut L) -> Frame<L> {
        if L::FRAME_HOOKS {
            lang.frame_leave(self, None);
        }
        let f = self.frames.pop().expect("frame");
        self.handlers.truncate(f.handlers as usize);
        let hi = (f.extent as usize).max(self.top.min(self.stack.len()));
        self.clear(f.func as usize, hi);
        self.top = f.func as usize;
        f
    }

    /// Write exactly `vals` (none included) at the parked suspension point, as a caller wanting
    /// the suspension's result count sees them; for [`run`] after a `Yield`. (`Resume::Next`
    /// always delivers at least one value.)
    pub fn deliver_resume(&mut self, vals: &[L::Value]) {
        let Some((dst, want)) = self.resume.take() else {
            return;
        };
        self.extra.clear();
        let n = vals.len();
        let count = if want < 0 { n } else { want as usize };
        self.ensure(dst + count.max(n));
        for (i, slot) in self.stack[dst..dst + count].iter_mut().enumerate() {
            let v = vals.get(i).map_or_else(Default::default, step::copy_val::<L>);
            // SAFETY: the slot holds a value.
            unsafe { step::put::<L>(slot, v) };
        }
        if want < 0 {
            self.top = dst + n;
        }
    }

    /// The first of the `n` values that the outermost function returned; the others go to `out`.
    fn returned(&mut self, n: usize) -> L::Value {
        let start = self.top - n;
        let mut vals = self.stack[start..self.top].iter_mut().map(std::mem::take);
        let first = vals.next().unwrap_or_default();
        self.out.extend(vals);
        self.top = start;
        first
    }

    /// Write resume values at the parked suspension point.
    fn deliver_values(&mut self, first: L::Value) {
        let Some((dst, want)) = self.resume.take() else {
            return;
        };
        let extra = std::mem::take(&mut self.extra);
        let n = 1 + extra.len();
        let count = if want < 0 { n } else { want as usize };
        self.ensure(dst + count.max(n));
        let mut vals = std::iter::once(first).chain(extra);
        for i in 0..count {
            self.stack[dst + i] = vals.next().unwrap_or_default();
        }
        if want < 0 {
            self.top = dst + n;
        }
    }
}

/// Call `f` with `args` on `th` (from a native, a slow hook, or the embedder), running
/// bytecode callees to completion. The results stay on the thread until [`Thread::pop_rets`].
pub fn call<L: Lang>(lang: &mut L, th: &mut Thread<L>, f: L::Value, args: &[L::Value]) -> Result<Rets, L::Value> {
    let at = th.call_base();
    th.ensure(at + 1 + args.len());
    th.stack[at] = f;
    for (i, a) in args.iter().enumerate() {
        th.stack[at + 1 + i] = step::copy_val::<L>(a);
    }
    th.top = at + 1 + args.len();
    let floor = th.floor;
    let began = super::ticks::began(lang, th);
    let r = invoke(lang, th, at, args.len());
    th.floor = floor;
    super::ticks::ended(lang, th, began);
    r
}

/// [`call1`] with `receiver` in the slot below the callee, where a language with
/// [`Lang::CALL_RECEIVER`] keeps it.
pub fn call1_on<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    receiver: L::Value,
    f: L::Value,
    args: impl ExactSizeIterator<Item = L::Value>,
) -> Result<L::Value, L::Value> {
    let below = th.call_base();
    let (at, nargs) = (below + 1, args.len());
    th.ensure(at + 1 + nargs);
    th.stack[below] = receiver;
    th.stack[at] = f;
    for (slot, a) in th.stack[at + 1..].iter_mut().zip(args) {
        *slot = a;
    }
    th.top = at + 1 + nargs;
    let floor = th.floor;
    let began = super::ticks::began(lang, th);
    let r = invoke(lang, th, at, nargs);
    th.floor = floor;
    super::ticks::ended(lang, th, began);
    if th.aside.is_some() {
        return r.map(|_| Default::default());
    }
    let r = r.map(|r| if r.n == 0 { Default::default() } else { std::mem::take(&mut th.stack[r.start]) });
    th.clear(below, th.top.max(at + 1).min(th.stack.len()));
    th.top = below;
    r
}

/// [`call`] of closure `c` itself, its arguments moved in from `args`: for a language whose
/// function values do not hold a `Closure` the loop can find ([`Lang::callee`]). The callee's
/// slot holds the default value while the frame is entered, and `func`, the function, from then on.
///
/// # Safety
/// `c` stays alive and unmoved until the call returns.
pub unsafe fn call_closure<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    func: L::Value,
    args: impl ExactSizeIterator<Item = L::Value>,
) -> Result<Rets, L::Value> {
    let nargs = args.len();
    call_closure_with(lang, th, c, func, nargs, |win| {
        for (w, a) in win.iter_mut().zip(args) {
            *w = a;
        }
    })
}

/// [`call_closure`] with the `nargs` arguments written in place: `fill` gets the argument
/// window, every element of which holds the default value.
///
/// # Safety
/// `c` stays alive and unmoved until the call returns.
pub unsafe fn call_closure_with<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    c: *const Closure<L>,
    func: L::Value,
    nargs: usize,
    fill: impl FnOnce(&mut [L::Value]),
) -> Result<Rets, L::Value> {
    let at = th.call_base();
    th.ensure(at + 1 + nargs);
    th.stack[at] = Default::default();
    fill(&mut th.stack[at + 1..at + 1 + nargs]);
    th.top = at + 1 + nargs;
    let floor = th.floor;
    let began = super::ticks::began(lang, th);
    let r = (|| {
        if depth_ceiling(th.frames.len() as u32, th.max_depth).is_none() {
            return Err(lang.vm_error(VmError::StackOverflow));
        }
        let nat = enter(lang, th, c, at, nargs, -1)?;
        th.stack[at] = func;
        let stop = th.frames.len() - 1;
        th.nest += 1;
        let r = dispatch(lang, th, stop, None, nat.then_some(0));
        th.loop_ended();
        match r? {
            Exit::Return(n) => Ok(Rets { start: at, n }),
            Exit::Suspend(_) => unreachable!("nested loops do not suspend"),
        }
    })();
    if r.is_err() && th.aside.is_none() {
        let hi = th.top.max(at + 1).min(th.stack.len());
        th.clear(at, hi);
        th.top = at;
    }
    th.floor = floor;
    super::ticks::ended(lang, th, began);
    r
}

/// [`call`] keeping only the first result.
pub fn call1<L: Lang>(lang: &mut L, th: &mut Thread<L>, f: L::Value, args: &[L::Value]) -> Result<L::Value, L::Value> {
    let r = call(lang, th, f, args)?;
    // Transfer the first result before releasing the rest. A counted value
    // keeps its single reference across the call boundary.
    let v = if r.n == 0 { Default::default() } else { std::mem::take(&mut th.stack[r.start]) };
    th.pop_rets(r);
    Ok(v)
}

fn invoke<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: usize, mut nargs: usize) -> Result<Rets, L::Value> {
    // SAFETY: `th` outlives the call.
    let _running = (th.nest == 0).then(|| {
        let held = super::ticks::counts(lang);
        unsafe { Running::new(th.polls(held), held) }
    });
    let fail = |th: &mut Thread<L>, e: L::Value| {
        let hi = th.top.max(func + 1).min(th.stack.len());
        th.clear(func, hi);
        th.top = func;
        Err(e)
    };
    loop {
        match L::callee(&th.stack[func]) {
            Callee::Closure(c) => {
                let c = c as *const Closure<L>;
                if depth_ceiling(th.frames.len() as u32, th.max_depth).is_none() {
                    let e = lang.vm_error(VmError::StackOverflow);
                    return fail(th, e);
                }
                // SAFETY: slot `func` holds the closure.
                let nat = unsafe {
                    let slot = th.stack.as_mut_ptr().add(func);
                    let eager = eager(lang);
                    if enter_quick::<L, false>(lang, th, c, slot, nargs, -1, None, eager) {
                        false
                    } else if enter_quick::<L, true>(lang, th, c, slot, nargs, -1, None, eager) {
                        true
                    } else {
                        // The poll of the entry is one of the loop that is to run the function.
                        th.nest += 1;
                        let entered = enter(lang, th, c, func, nargs, -1);
                        let stops = th.yield_pending();
                        th.nest -= 1;
                        match entered {
                            Ok(_) if stops => {
                                th.attention.remove(super::debug::attn::YIELD);
                                return Err(th.set_aside(th.frames.len() - 1, L::Value::default()));
                            }
                            Ok(nat) => nat,
                            Err(e) => return fail(th, e),
                        }
                    }
                };
                let stop = th.frames.len() - 1;
                #[cfg(feature = "jit")]
                if nat {
                    th.nest += 1;
                    let out = jit::run(lang, th, 0);
                    th.loop_ended();
                    return match ended(lang, th, stop, out) {
                        Ok(()) => Ok(Rets { start: func, n: th.top - func }),
                        Err((e, _)) => Err(e),
                    };
                }
                th.nest += 1;
                let r = dispatch(lang, th, stop, None, nat.then_some(0));
                th.loop_ended();
                return match r? {
                    Exit::Return(n) => Ok(Rets { start: func, n }),
                    Exit::Suspend(_) => unreachable!("nested loops do not suspend"),
                };
            }
            Callee::Native => {
                match native_sync(lang, th, func, nargs) {
                    Ok(NativeRet::Return(n)) => return Ok(native_rets(th, func, n)),
                    Ok(NativeRet::Yield(_)) => {
                        let e = lang.vm_error(VmError::YieldOutside);
                        return fail(th, e);
                    }
                    Err(e) => return fail(th, e),
                }
            }
            Callee::Shell => {
                if let Err(e) = write_callee(lang, th, func, nargs) {
                    return fail(th, e);
                }
            }
            Callee::Other => {
                if let Some(n) = pass_on(lang, th, func, nargs, false) {
                    nargs = n;
                    continue;
                }
                th.floor = func + 1;
                th.top = func + 1 + nargs;
                match lang.call_other(th, NativeCall { func, nargs }) {
                    Ok(CallOther::Return(n)) => return Ok(native_rets(th, func, n)),
                    Ok(CallOther::Retry { nargs: n }) => nargs = n,
                    Err(e) => return fail(th, e),
                }
            }
        }
    }
}

impl<L: Lang> Thread<L> {
    /// The native that the innermost frame called made `turns` turns of a loop over a callback
    /// (see `TierCounters::looped`).
    pub fn native_looped(&self, turns: u32) {
        #[cfg(feature = "jit")]
        self.jit.turns.set(self.jit.turns.get().saturating_add(turns));
        if let Some(f) = self.frames.last() {
            let p: &Proto<L> = f.proto();
            p.tier.looped(turns, p.code.len());
        }
    }
}

/// The call of the value in slot `func` with `nargs` arguments as the dispatch loop's `Call`
/// makes it (`want` results placed at `func`, `-1`: all, setting the top), but running a
/// bytecode callee in a nested loop: native code's calls. The error says whether the call
/// itself raised it (a native, an uncallable value, overflow) rather than a bytecode callee.
/// `call`: the `Call` it is, its function and pc.
#[cfg(feature = "jit")]
pub(super) fn call_at<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    func: usize,
    mut nargs: usize,
    want: i32,
    call: Option<(&Proto<L>, usize)>,
) -> Result<(), (L::Value, bool)> {
    let mut again = false;
    loop {
        let callee = L::callee(&th.stack[func]);
        if again && (L::MATH || L::NATIVE_LEAVES) && matches!(callee, Callee::Native | Callee::Other) {
            // SAFETY: the window is in the stack.
            let done = call.map_or(Ok(InPlace::No), |(p, pc)| unsafe { builtin(lang, th, p, pc, func, nargs, want) });
            if done.map_err(|e| (e, true))? != InPlace::No {
                return Ok(());
            }
        }
        match L::callee(&th.stack[func]) {
            Callee::Closure(c) => {
                let c = c as *const Closure<L>;
                // The calling frame has where it goes on.
                let from = call.and_then(|(p, _)| Some((p, th.frames.last()?.pc as usize)));
                // SAFETY: slot `func` holds the closure.
                let nat = unsafe {
                    let slot = th.stack.as_mut_ptr().add(func);
                    let code = match (&*c).proto.vararg {
                        true => enter_varargs::<L, true>(lang, th, c, slot, nargs, want, from, false),
                        false => enter_quick::<L, true>(lang, th, c, slot, nargs, want, from, false),
                    };
                    if let Some((p, pc)) = call {
                        let caller = th.frames.len() - 1 - usize::from(code);
                        note_tail(&mut th.frames[caller], p, pc);
                    }
                    code || enter(lang, th, c, func, nargs, want).map_err(|e| (e, true))?
                };
                let stop = th.frames.len() - 1;
                if nat {
                    // Run the callee's native code here; the dispatch loop only finishes what it
                    // leaves (a resume exit or a throw). It runs as a nested loop: natives it calls
                    // may not suspend the thread.
                    th.nest += 1;
                    let out = jit::run(lang, th, 0);
                    th.loop_ended();
                    return ended(lang, th, stop, out);
                }
                return interpret(lang, th, stop, None);
            }
            Callee::Native => match native_sync(lang, th, func, nargs) {
                Ok(NativeRet::Return(n)) => {
                    // SAFETY: the native's results are the top `n` slots.
                    unsafe { finish_native(th, func, n, want) };
                    return Ok(());
                }
                Ok(NativeRet::Yield(_)) => return Err((lang.vm_error(VmError::YieldOutside), true)),
                Err(e) => return Err((e, true)),
            },
            Callee::Shell => write_callee(lang, th, func, nargs).map_err(|e| (e, true))?,
            Callee::Other => match other(lang, th, func, nargs) {
                Ok(CallOther::Return(n)) => {
                    // SAFETY: as above.
                    unsafe { finish_native(th, func, n, want) };
                    return Ok(());
                }
                Ok(CallOther::Retry { nargs: n }) => (nargs, again) = (n, true),
                Err(e) => return Err((e, true)),
            },
        }
    }
}

/// Run the frame at `stop` to its end in the interpreter, from where the innermost frame is.
pub(super) fn interpret<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    stop: usize,
    pending: Option<(L::Value, usize, bool)>,
) -> Result<(), (L::Value, bool)> {
    th.nest += 1;
    let r = dispatch(lang, th, stop, pending, None);
    th.loop_ended();
    match r {
        Ok(Exit::Return(_)) => Ok(()),
        Ok(Exit::Suspend(_)) => unreachable!("nested loops do not suspend"),
        Err(e) => Err((e, false)),
    }
}

/// The native code of the frame at `stop` ended with `out`: run what is left of it.
#[cfg(feature = "jit")]
fn ended<L: Lang>(lang: &mut L, th: &mut Thread<L>, stop: usize, out: Outcome<L::Value>) -> Result<(), (L::Value, bool)> {
    match out {
        Outcome::Return(src, n) => {
            // SAFETY: the callee frame is innermost; its results are in the stack.
            let (f, count) = unsafe { pop_return(lang, th, src, n) };
            th.top = f.func as usize + count;
            Ok(())
        }
        Outcome::Returned(func, count) => {
            th.top = func + count;
            Ok(())
        }
        Outcome::Resume => interpret(lang, th, stop, None),
        Outcome::Throw(e, at, raised) => interpret(lang, th, stop, Some((e, at, raised))),
        Outcome::Suspend(v) => Err((th.set_aside(stop, v), false)),
    }
}

/// Run the frame at `stop` to its end, as [`call_at`] does. Native code called it directly, and its
/// own left with `word`, `jf` its frame.
#[cfg(feature = "jit")]
pub(super) fn land<L: Lang>(
    lang: &mut L,
    th: &mut Thread<L>,
    jf: &mut jit::Frame<L>,
    word: u64,
    stop: usize,
) -> Result<(), (L::Value, bool)> {
    let mut again = 0;
    let mut out = jit::left(lang, th, jf, word, (None, stop), &mut again);
    if again != 0 {
        th.nest += 1;
        out = jit::run(lang, th, again);
        th.loop_ended();
    }
    ended(lang, th, stop, out)
}

fn native_rets<L: Lang>(th: &mut Thread<L>, func: usize, n: usize) -> Rets {
    let top = th.top;
    let n = n.min(top - func);
    // SAFETY: `top - n..top` and `func..` are in the stack.
    unsafe { ret_move(th, top - n, n, func, -1, top) };
    th.top = func + n;
    Rets { start: func, n }
}

/// Run a parked thread (a coroutine resume) until its base frame returns or it suspends.
/// `pending` is raised at the suspension point first. Panics if a loop already runs on it.
pub fn run<L: Lang>(lang: &mut L, th: &mut Thread<L>, pending: Option<L::Value>) -> Result<Exit<L::Value>, L::Value> {
    assert!(th.nest == 0 && !th.frames.is_empty(), "run on a busy or empty thread");
    th.out.clear();
    let began = super::ticks::began(lang, th);
    th.nest = 1;
    let pending = pending.map(|e| {
        th.resume = None;
        let pc = th.frames.last().map_or(0, |f| (f.pc as usize).saturating_sub(1));
        (e, pc, true)
    });
    #[cfg(feature = "jit")]
    th.jit.wake();
    #[cfg(feature = "jit")]
    let entry = if pending.is_none() { jit::on_resume(lang, th) } else { None };
    #[cfg(not(feature = "jit"))]
    let entry = None;
    let r = dispatch(lang, th, 0, pending, entry);
    th.nest = 0;
    #[cfg(feature = "jit")]
    th.jit.rest();
    super::ticks::ended(lang, th, began);
    r
}

/// What a thread that [`go_on`] ran stopped for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Went {
    Yielded,
    Awaits,
    Returned,
    Threw,
}

/// Go on with a thread that is parked at a suspension which takes one value, `v`, until it stops again:
/// what that gives is in `v` then, and any more values where [`run`] puts them.
pub fn go_on<L: Lang>(lang: &mut L, th: &mut Thread<L>, v: &mut L::Value) -> Went {
    if let (Some((dst, 1)), true) = (th.resume, th.extra.is_empty() && !th.frames.is_empty()) {
        th.resume = None;
        std::mem::swap(&mut th.stack[dst], v);
    } else {
        th.deliver_values(std::mem::take(v));
    }
    let (first, went) = match run(lang, th, None) {
        Ok(Exit::Suspend(Suspend::Yield(x))) => (x, Went::Yielded),
        Ok(Exit::Suspend(Suspend::Await(x))) => (x, Went::Awaits),
        Ok(Exit::Suspend(Suspend::Done(x))) => (x, Went::Returned),
        Ok(Exit::Suspend(Suspend::Throw(x))) | Err(x) => (x, Went::Threw),
        Ok(Exit::Return(n)) => (th.returned(n), Went::Returned),
    };
    *v = first;
    went
}

/// A coroutine over `f(args...)`: a yieldable thread from the language's frame pool.
pub fn coroutine<L: Lang>(lang: &mut L, f: L::Value, args: &[L::Value]) -> Result<Coroutine<Thread<L>>, L::Value> {
    let mut th = match lang.frame_pool() {
        Some(p) => Thread::with_pool(p),
        None => Thread::new(),
    };
    th.yieldable = true;
    th.prepare(lang, f, args)?;
    Ok(Coroutine::new(th))
}

impl<L: Lang> Body<L, L::Value> for Thread<L> {
    fn deliver(&mut self, signal: Resume<L::Value>) -> Delivery<L::Value> {
        match signal {
            Resume::Next(v) => {
                self.deliver_values(v);
                Delivery::Run {
                    pending_throw: None,
                }
            }
            Resume::Throw(e) => {
                self.resume = None;
                self.extra.clear();
                Delivery::Run {
                    pending_throw: Some(e),
                }
            }
            Resume::Return(v) => Delivery::Finish(Suspend::Done(v)),
        }
    }

    fn run(&mut self, host: &mut L, pending_throw: Option<L::Value>) -> Suspend<L::Value> {
        // A newly rebuilt driver starts with its first yield already parked.
        #[cfg(feature = "jit")]
        if std::mem::take(&mut self.jit.parked_yield) {
            return Suspend::Yield(L::Value::default());
        }
        match run(host, self, pending_throw) {
            Ok(Exit::Return(n)) => Suspend::Done(self.returned(n)),
            Ok(Exit::Suspend(s)) => s,
            Err(e) => Suspend::Throw(e),
        }
    }

    fn release(mut self, host: &mut L) {
        self.reset();
        if let Some(p) = host.frame_pool() {
            self.release(p);
        }
    }
}
