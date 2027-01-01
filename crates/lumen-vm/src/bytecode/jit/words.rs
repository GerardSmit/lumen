//! Functions entered on words ([`Lang::JIT_FUNCTION`]): native code that gets its arguments and gives its
//! result in registers of the machine, each a word of the language's encoding, and has no register of
//! its own on the register stack. Of such a call the native frame only says which function it is of and
//! where it was made. The thread's frame, at slots past those of its caller, is made from that when code
//! asks for it that is not native ([`helpers::parts`]), and goes when the call returns.
//!
//! The function owes its caller the reference of the word it returns. It returns the encoding's hole
//! when it threw: its native frame has the exception then.

use std::cell::Cell;

use lumen_codegen::opt::OptLevel;

use super::{caches, helpers, hint, Ctx, Frame, JitMode, PackFns, Tail};
use crate::bytecode::insn::in_tail;
use crate::bytecode::lang::Callee;
use crate::bytecode::run::{builtin, InPlace, pop_return, ready_for_call};
use crate::bytecode::thread::{self, call_at, Thread};
use crate::bytecode::{Closure, CmpOp, Lang, Proto};
use crate::exec::native;

/// The functions run in place around a call, one in another, that its code has no constants for.
pub(super) const MOST_PLACES: usize = 4;
/// The arguments of a call on words, and the parameters of a function entered so.
pub(super) const MOST_ARGS: usize = super::MOST_WORDS;

/// In the word of [`Tail::at`] and [`Tail::late`]: the rest of it is the address of the [`CallSite`].
pub(super) const ON_WORDS: u64 = 1 << 63;

/// Where the word of the function is that a call is of.
#[derive(Clone, Copy, Debug)]
pub(super) enum Held {
    /// [`Tail::func`].
    Frame,
    /// [`Tail::places`].
    Place(usize),
    /// The code has it for a constant.
    Known(u64),
}

/// A call as the code that makes it knows it.
#[derive(Debug)]
pub(super) struct Made {
    pub(super) of: Held,
    pub(super) pc: u32,
    /// Where the caller goes on.
    pub(super) next: u32,
    /// It is in tail position.
    pub(super) tail: bool,
}

/// A call on words.
#[derive(Debug)]
pub(super) struct CallSite {
    /// The calls run in place around it, the outermost first.
    pub(super) around: Vec<Made>,
    pub(super) call: Made,
    /// The words it gives: the function, the receiver and the arguments.
    pub(super) given: usize,
    /// Those it gives for [`Tail::places`].
    pub(super) places: usize,
    /// The code that makes it has its registers on the stack.
    pub(super) on_slots: bool,
    /// It is of no one function: it is made here also when that never has code for it.
    pub(super) any: bool,
    /// How much was known of the calls of the function that makes it (`ProtoJit::noted`), and whether that
    /// is more by now.
    pub(super) noted: u32,
    pub(super) more: Cell<bool>,
}

impl Tail {
    /// The call that a frame entered on words is of, while the thread does not know of it.
    pub(super) fn call(&self) -> Option<*const CallSite> {
        let word = (self.late as u64) << 32 | self.at as u64;
        (word & ON_WORDS != 0).then_some((word & !ON_WORDS) as usize as *const CallSite)
    }

    fn word_of(&self, of: Held) -> u64 {
        match of {
            Held::Frame => self.func,
            Held::Place(k) => self.places[k],
            Held::Known(w) => w,
        }
    }
}

/// The encoding of the words.
pub(super) fn words<L: Lang>() -> PackFns {
    L::JIT_FIELD.expect("a language whose functions are entered on words").words
}

/// The encoding of a language that has words at all.
pub(super) fn own_words<L: Lang>() -> PackFns {
    let table = || L::JIT_TABLE.and_then(|t| t.array).map(|a| a.words);
    L::JIT_FIELD.map(|f| f.words).or_else(|| L::JIT_ELEM.map(|e| e.words)).or_else(table).expect("a language with words")
}

/// Release what the word `w` holds, a handle whose count one was taken from: the last one, or one of those
/// that may be as many as there can be.
pub(super) unsafe extern "C" fn h_release_taken<L: Lang>(w: u64) {
    let (words, rc) = (own_words::<L>(), L::JIT.and_then(|s| s.rc).expect("counted handles"));
    let at = ((w & words.layout.payload_mask) as *mut u8).offset(rc.offset as isize);
    let (left, most) = if rc.wide { (at.cast::<u64>().read(), u64::MAX) } else { (at.cast::<u32>().read().into(), u32::MAX.into()) };
    let back = match left {
        0 => 1,
        n if rc.sticky && n == most - 1 => most,
        _ => return,
    };
    if left == 0 && L::let_die(w) {
        return;
    }
    if rc.wide { at.cast::<u64>().write(back) } else { at.cast::<u32>().write(back as u32) }
    if left == 0 {
        (words.release)(w);
    }
}

/// `h_release_taken`.
pub(super) type HReleaseTaken = unsafe extern "C" fn(u64);

/// The value that `w` is the word of.
pub(super) unsafe fn value<L: Lang>(w: u64) -> L::Value {
    let mut v = std::mem::MaybeUninit::<L::Value>::uninit();
    (words::<L>().unpack)(w, v.as_mut_ptr().cast());
    v.assume_init()
}

/// The word of `v`, with a reference of its own.
pub(super) unsafe fn word<L: Lang>(v: L::Value) -> u64 {
    let words = words::<L>();
    match words.word {
        Some(word) => word(std::ptr::from_ref(&*std::mem::ManuallyDrop::new(v)).cast()),
        None => (words.pack)(std::ptr::from_ref(&v).cast()),
    }
}

/// Release what `w` holds.
pub(super) unsafe fn release<L: Lang>(w: u64) {
    (words::<L>().release)(w)
}

/// The word of the number that the value of `w`, which something else keeps, [counts as](Lang::counts_as), or
/// the hole.
pub(super) unsafe extern "C" fn h_counts<L: Lang>(lang: *const L, w: u64, adds: u32) -> u64 {
    let v = std::mem::ManuallyDrop::new(value::<L>(w));
    match crate::bytecode::step::number_of(&*lang, &v, adds != 0) {
        Some(n) => word::<L>(L::from_num(n)),
        None => words::<L>().layout.hole,
    }
}

/// Whether the comparison numbered `op` holds for the values of `x` and `y`, which something else keeps:
/// 0 / 1, or 2 where [`Lang::compare_fast`] does not tell.
pub(super) unsafe extern "C" fn h_ordered<L: Lang>(x: u64, y: u64, op: u32) -> u32 {
    let (x, y) = (std::mem::ManuallyDrop::new(value::<L>(x)), std::mem::ManuallyDrop::new(value::<L>(y)));
    let op = [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge][op as usize];
    crate::bytecode::step::cmp_fast::<L>(op, &x, &y).map_or(2, u32::from)
}

/// Tell the thread and the language of the call that `f`, a frame entered on words, is of, if they do
/// not know of it. Those of its caller are innermost.
pub(super) unsafe fn tell<L: Lang>(lang: &mut L, th: &mut Thread<L>, f: *mut Frame<L>) -> bool {
    let Some(site) = (*f).tail.call() else { return false };
    for made in (*site).around.iter().chain([&(*site).call]) {
        let func = (*f).tail.word_of(made.of);
        push(lang, th, func, made, (*f).tail.hands as u32);
    }
    let own = th.frames.last().unwrap_unchecked();
    (*f).chunk = own.proto();
    let t = &mut (*f).tail;
    (t.base, t.closure, t.site, t.at, t.late) = (own.base as usize, own.closure.cast(), site, 0, 0);
    true
}

/// Push the frame of the call `made` of the function of the word `func`, which gives nothing back. Its
/// registers are empty. `handlers` are those that the thread had then.
unsafe fn push<L: Lang>(lang: &mut L, th: &mut Thread<L>, func: u64, made: &Made, handlers: u32) {
    let late = L::JIT_LATE.unwrap_unchecked();
    let caller = th.frames.last_mut().unwrap_unchecked();
    caller.pc = made.next;
    caller.tails += u32::from(made.tail);
    let (from, at, tails) = (caller.proto() as *const Proto<L>, caller.extent as usize + 1, caller.tails);
    th.ensure(at + 1);
    th.stack[at] = value::<L>(func);
    let Callee::Closure(c) = L::callee(&th.stack[at]) else { unreachable!("a function entered on words") };
    let c: *const Closure<L> = c;
    let p: *const Proto<L> = &*(*c).proto;
    let extent = at + 1 + (*p).max_stack as usize;
    th.ensure(extent);
    th.frames.push(thread::Frame {
        closure: c,
        func: at as u32,
        base: at as u32 + 1,
        extent: extent as u32,
        pc: 0,
        nvarargs: 0,
        handlers,
        want: 0,
        tails,
    });
    (late.enter)(lang, &th.stack[at], &*p, &*from, made.pc as usize);
}

/// Pop the innermost frame, one of [`push`].
unsafe fn pop<L: Lang>(lang: &mut L, th: &mut Thread<L>) {
    let base = th.frames.last().unwrap_unchecked().base as usize;
    pop_return(lang, th, base, 0);
}

/// Pop the frames of the calls run in place around the one that `f`, whose own is gone, is of.
pub(super) unsafe fn leave_around<L: Lang>(lang: &mut L, th: &mut Thread<L>, f: *mut Frame<L>) {
    for _ in &(*(*f).tail.site).around {
        pop(lang, th);
    }
}

/// The function of `f`, entered on words, returns, and the thread knows of its call.
pub(super) unsafe extern "C" fn h_leave_words<L: Lang>(f: *mut Frame<L>) {
    let (lang, th) = helpers::context(f);
    pop(lang, th);
    leave_around(lang, th, f);
}

pub(super) type HLeaveWords<L> = unsafe extern "C" fn(*mut Frame<L>);

/// Make the call `site` as the interpreter does, of the words `given`: the word it returns. `places` are
/// those of [`Tail::places`]. The frame that makes it is innermost.
unsafe fn call<L: Lang>(lang: &mut L, th: &mut Thread<L>, site: &CallSite, given: &[u64], places: &[u64]) -> Result<u64, (L::Value, bool)> {
    for made in &site.around {
        let func = match made.of {
            Held::Known(w) => w,
            Held::Place(k) => places[k],
            Held::Frame => unreachable!("the function called itself"),
        };
        push(lang, th, func, made, th.handlers.len() as u32);
    }
    let caller = th.frames.last_mut().unwrap_unchecked();
    caller.pc = site.call.next;
    let (p, first) = (caller.proto() as *const Proto<L>, caller.extent as usize);
    if (*p).jit.is_plain_at(site.call.pc as usize, (given[0] & words::<L>().layout.payload_mask) as usize) {
        if let Some(r) = known(lang, th, &*p, site, given, first) {
            return r;
        }
    }
    th.ensure(first + given.len());
    for (k, &w) in given.iter().enumerate() {
        // The receiver is below the function.
        th.stack[first + if k < 2 { 1 - k } else { k }] = value::<L>(w);
    }
    let (func, nargs, pc) = (first + 1, given.len() - 2, site.call.pc as usize);
    let leaf = (L::MATH || L::NATIVE_LEAVES) && matches!(L::callee(&th.stack[func]), Callee::Native | Callee::Other);
    if let Some(counts) = &mut th.jit.exits {
        counts.helper(&*p, pc, if leaf { "native" } else { "call" });
    }
    let known = leaf && (*p).jit.is_plain::<L>(pc, &th.stack[func]);
    let done = match known.then(|| helpers::known_native(lang, th, &*p, pc, func, nargs, 1)).flatten() {
        Some(r) => r.map(|()| InPlace::Yes),
        None if leaf => builtin(lang, th, &*p, pc, func, nargs, 1),
        None => Ok(InPlace::No),
    };
    let r = match done {
        Ok(InPlace::Yes | InPlace::Moved) => Ok(()),
        Ok(InPlace::No) => {
            let mark = hint::mark(th);
            let r = call_at(lang, th, func, nargs, 1, Some((&*p, pc)));
            hint::unmark(th, mark);
            r
        }
        Err(e) => Err((e, true)),
    };
    site.more.set((*p).jit.noted.get() != site.noted);
    let r = r.map(|()| word::<L>(std::mem::take(&mut th.stack[func])));
    for k in first..first + given.len() {
        th.stack[k] = L::Value::default();
    }
    for _ in &site.around {
        pop(lang, th);
    }
    r
}

/// [`call`] where the function is the native it is known for ([`Lang::call_known`]), if it can be called on
/// words: nothing of the call is on the register stack, whose first free slot is `free`.
#[inline(always)]
unsafe fn known<L: Lang>(
    lang: &mut L, th: &mut Thread<L>, p: &Proto<L>, site: &CallSite, given: &[u64], free: usize,
) -> Option<Result<u64, (L::Value, bool)>> {
    th.ensure(free + 1);
    (th.floor, th.top) = (free, free);
    let mark = hint::mark(th);
    let r = lang.call_known_words(th, given);
    hint::unmark(th, mark);
    let r = r?;
    if let Some(counts) = &mut th.jit.exits {
        counts.helper(p, site.call.pc as usize, "native");
    }
    site.more.set(p.jit.noted.get() != site.noted);
    for _ in &site.around {
        pop(lang, th);
    }
    Some(r.map_err(|e| (e, true)))
}

/// The convention is that of the function it enters ([`native::Entry`]).
#[cfg(target_arch = "x86_64")]
type Enter<L> = unsafe extern "sysv64" fn(*mut Frame<L>, usize, *const u64) -> u64;
#[cfg(not(target_arch = "x86_64"))]
type Enter<L> = unsafe extern "C" fn(*mut Frame<L>, usize, *const u64) -> u64;

/// Code that enters a function on words that are in memory: the frame for it, its entry and the words, which
/// are those of a call ([`CallSite::given`]).
pub(super) struct Given<L: Lang> {
    /// None where it could not be made.
    enter: Option<Enter<L>>,
    _keep: Option<Box<dyn std::any::Any>>,
}

impl<L: Lang> Given<L> {
    /// For functions of `count` parameters.
    fn new(count: usize) -> Given<L> {
        let cfg = native::config(16, None, native::wasm_host());
        let made = super::generate(super::translate::enter_given(count), &cfg, "enter on words", OptLevel::Fast, false, &|| true);
        match made.and_then(|code| native::load(code, &cfg, &|_, _| None, &mut |_| false)) {
            // SAFETY: the function was built with this signature.
            Ok(l) => Given { enter: Some(unsafe { std::mem::transmute::<usize, Enter<L>>(l.entry) }), _keep: Some(l.keep) },
            Err(_) => Given { enter: None, _keep: None },
        }
    }
}

/// Make the call that ends before `pc` of the function `caller`, whose frame is innermost and has its registers
/// in place, on words: `nargs` arguments behind the closure `c` at the register `slot`, where its result comes
/// if one is wanted. None, with nothing changed, when it is to be made another way. The error says whether the
/// call itself raised it.
///
/// # Safety
/// As for `run::enter`.
// What it has on the stack would keep the op that calls it from ending in a jump.
#[inline(never)]
pub(in crate::bytecode) unsafe fn call_given<L: Lang>(
    lang: &mut L, th: &mut Thread<L>, c: *const Closure<L>, slot: *mut L::Value, nargs: usize, want: i32, (caller, pc): (&Proto<L>, usize),
) -> Option<Result<(), (L::Value, bool)>> {
    let (late, p) = (L::JIT_LATE?, &*(*c).proto);
    let (count, at) = (p.nparams as usize, pc - 1);
    let tail = L::TAIL_NEST != 0 && in_tail(caller.code[at], caller.code[pc]);
    if tail || !(0..=1).contains(&want) || !ready_for_call(th, th.frames.len() as u32 + 1) || lang.jit_mode() == JitMode::Off
        || p.debug.trapped() || (late.callee)(p).is_none() || !(late.site)(caller, at) || !helpers::calls_may_nest(th)
    {
        return None;
    }
    if !super::has_words(p) {
        // enter_quick left this call for the entry hook to count. At the
        // normal hotness threshold, request the form this caller can use.
        let first = p.tier.fstate.get() == super::FS_COLD && lang.jit_mode() == JitMode::Background
            && !p.native_requested() && super::backend_available::<L>()
            && super::calls_enough(p.tier.calls.get().wrapping_add(1), p.code.len(), native::worker::idle())
            && native::worker::available();
        if (p.jit.hot.get() || first) && !super::makes_lists(p) {
            super::ask_words(lang, &*c, &*slot, nargs);
        }
        return None;
    }
    let enter = th.jit.given[count].get_or_insert_with(|| Given::new(count)).enter?;
    // Keep this entry through argument packing and the call, including reentry.
    let code = p.jit.on_words.code.borrow().code.clone()?;
    let ctx = Ctx { lang: lang as *mut L, th: th as *mut Thread<L> };
    let last = th.jit.enter(ctx, true);
    let f = th.jit.top;
    if f >= th.jit.words_end || !lang.jit_count_call() {
        th.jit.left(last);
        return None;
    }
    // Code entered on words expects its caller to have counted the call.
    // Charge only after every check that could leave it for normal dispatch.
    if L::SAFEPOINTS {
        th.poll_in -= 1;
    }
    let pack = words::<L>().pack;
    let func = slot.offset_from(th.stack.as_ptr()) as usize;
    let nil = L::Value::default();
    let mut given = [0; 2 + MOST_ARGS];
    given[0] = pack(slot.cast());
    given[1] = pack(if L::CALL_RECEIVER && func > 0 { slot.sub(1) } else { &raw const nil }.cast());
    for k in 0..count {
        given[2 + k] = pack(if k < nargs { slot.add(1 + k) } else { &raw const nil }.cast());
    }
    let site = CallSite {
        around: Vec::new(),
        call: Made { of: Held::Frame, pc: at as u32, next: pc as u32, tail: false },
        given: 2 + count,
        places: 0,
        on_slots: true,
        any: true,
        noted: caller.jit.noted.get(),
        more: Cell::new(false),
    };
    let own = th.frames.last_mut().unwrap_unchecked();
    own.pc = pc as u32;
    let tails = std::mem::replace(&mut th.jit.tails, own.tails);
    let of = std::ptr::from_ref(&site) as u64 | ON_WORDS;
    (*f).tail.func = given[0];
    ((*f).tail.at, (*f).tail.late) = (of as u32, (of >> 32) as u32);
    let w = caches::entered::<L, _>(th, || enter(f, code.entry, given.as_ptr()));
    th.jit.tails = tails;
    let r = if w == words::<L>().layout.hole { Err((std::mem::take(&mut (*f).exception), (*f).tail.raised != 0)) } else { Ok(value::<L>(w)) };
    th.jit.left(last);
    let release = words::<L>().release;
    if r.is_ok() {
        release(w);
    }
    for &w in &given[..2 + count] {
        release(w);
    }
    for k in func + 1..=func + nargs {
        th.stack[k] = L::Value::default();
    }
    Some(r.map(|v| th.stack[func] = if want == 1 { v } else { L::Value::default() }))
}

/// What [`h_call_words`] gives where the interpreter has to make the call, no word at all: this time, or
/// each time as the function is `never` entered on words.
pub(super) const fn declined(hole: u64, never: bool) -> u64 {
    hole | if never { 2 } else { 1 }
}

/// Make the call `site` from the code of `f` as the interpreter does, of the words at `given`, behind
/// which those for [`Tail::places`] are. The word it returns, or the hole when it throws, the exception
/// then in `f`.
pub(super) unsafe extern "C" fn h_call_words<L: Lang>(f: *mut Frame<L>, site: *const CallSite, given: *const u64) -> u64 {
    let (lang, th) = helpers::parts(f);
    let (site, hole) = (&*site, words::<L>().layout.hole);
    // The code gives the words of its next call in the same place.
    let mut all = [0; 2 + MOST_ARGS + MOST_PLACES];
    let count = site.given + site.places;
    std::ptr::copy_nonoverlapping(given, all.as_mut_ptr(), count);
    let (given, places) = all[..count].split_at(site.given);
    let tails = th.frames.last().unwrap_unchecked().tails as usize + site.around.iter().filter(|m| m.tail).count();
    let full = L::TAIL_NEST != 0 && site.call.tail && tails >= L::TAIL_NEST as usize;
    if full || !helpers::calls_may_nest(th) {
        return declined(hole, false);
    }
    super::install_finished();
    let func = value::<L>(given[0]);
    // A call that may be of several functions finds no code of one that makes lists of its arguments.
    let never = matches!(L::callee(&func), Callee::Closure(c) if site.any && super::makes_lists(&c.proto) || !super::ask_words(lang, c, &func, site.given - 2));
    drop(func);
    if never && !site.any {
        return declined(hole, true);
    }
    let top = th.jit.past(f);
    th.jit.turns.set(0);
    th.frames.last_mut().unwrap_unchecked().pc = site.call.next;
    let r = match helpers::asked(lang, th) {
        Ok(()) => call(lang, th, site, given, places),
        Err(e) => Err((e, true)),
    };
    th.jit.top = top;
    if site.more.get() {
        super::slow_call(lang, th, if site.on_slots { None } else { given_of(f) });
    }
    if site.on_slots {
        helpers::refresh(f, th);
    }
    r.unwrap_or_else(|(e, raised)| {
        (*f).exception = e;
        (*f).tail.raised = raised as u64;
        hole
    })
}

/// Whether a call for which [`LateFrames::count`](super::LateFrames::count) found something due, or a loop that
/// polls, can go on as others do: nobody has to know of the calls that it is in.
pub(super) unsafe extern "C" fn h_call_goes_on<L: Lang>(f: *mut Frame<L>) -> u32 {
    let (lang, th) = helpers::context(f);
    let idle = L::JIT_LATE.unwrap_unchecked().idle;
    u32::from(th.attention.get() == 0 && th.poll_in > 0 && !super::any_finished() && helpers::calls_may_nest(th) && idle(lang))
}

pub(super) type HCallGoesOn<L> = unsafe extern "C" fn(*mut Frame<L>) -> u32;

pub(super) type HCallWords<L> = unsafe extern "C" fn(*mut Frame<L>, *const CallSite, *const u64) -> u64;

/// The function that `f` was entered for declines, whose receiver and `count` parameters are at `given`:
/// make the call as the interpreter does. What it gives is what the function would.
pub(super) unsafe extern "C" fn h_enter_words<L: Lang>(f: *mut Frame<L>, given: *const u64, count: u32) -> u64 {
    let (lang, th) = helpers::context(f);
    if !std::ptr::eq(f, th.jit.first()) {
        helpers::parts(f.sub(1));
    }
    let site = &*(*f).tail.call().expect("entered on words just now");
    let mut all = [0; 2 + MOST_ARGS];
    all[0] = (*f).tail.word_of(site.call.of);
    super::entry_on_words_failed(lang, &value::<L>(all[0]), count as usize);
    std::ptr::copy_nonoverlapping(given, all.as_mut_ptr().add(1), 1 + count as usize);
    let places = (*f).tail.places;
    (*f).tail.late = 0;
    let top = std::mem::replace(&mut th.jit.top, f);
    if L::SAFEPOINTS && lang.tick_budget().is_some() {
        // The code that calls counted this one.
        th.poll_in += 1;
    }
    let r = call(lang, th, site, &all[..2 + count as usize], &places);
    th.jit.top = top;
    r.unwrap_or_else(|(e, raised)| {
        (*f).exception = e;
        (*f).tail.raised = raised as u64;
        words::<L>().layout.hole
    })
}

pub(super) type HEnterWords<L> = unsafe extern "C" fn(*mut Frame<L>, *const u64, u32) -> u64;

/// The references of its own that code has around what may run any code, at most.
pub(super) const MOST_OWED: usize = 64;

/// The code of `f`, entered on words, returns as a call it made threw what `from` has, which `f` has
/// then. The `count` words at `owed` are references that the code had.
pub(super) unsafe extern "C" fn h_thrown<L: Lang>(f: *mut Frame<L>, from: *mut Frame<L>, owed: *const u64, count: u32) {
    if !std::ptr::eq(f, from) {
        (*f).exception = std::mem::take(&mut (*from).exception);
    }
    (*f).tail.raised = 0;
    let mut all = [0; MOST_OWED];
    std::ptr::copy_nonoverlapping(owed, all.as_mut_ptr(), count as usize);
    if (*f).tail.call().is_none() {
        h_leave_words(f);
    }
    for &w in &all[..count as usize] {
        (words::<L>().release)(w);
    }
}

pub(super) type HThrown<L> = unsafe extern "C" fn(*mut Frame<L>, *mut Frame<L>, *const u64, u32);

/// Have the code that runs for `f`, entered on words, compiled anew.
pub(super) unsafe fn again<L: Lang>(lang: &mut L, f: *mut Frame<L>) {
    let t = &(*f).tail;
    let site = t.call().unwrap_or(t.site);
    let func = value::<L>(t.word_of((*site).call.of));
    if let Callee::Closure(c) = L::callee(&func) {
        if let Some(given) = super::given_for(&c.proto, (*site).given - 2) {
            super::send_words(lang, c, &func, given);
        }
    }
}

/// What the code is for that runs for `f`, entered on words.
unsafe fn given_of<L: Lang>(f: *mut Frame<L>) -> Option<super::PerCount> {
    let t = &(*f).tail;
    let site = t.call().unwrap_or(t.site);
    let func = value::<L>(t.word_of((*site).call.of));
    let Callee::Closure(c) = L::callee(&func) else { return None };
    super::given_for(&c.proto, (*site).given - 2)
}

/// Go on in the interpreter with what a function entered on words has left to do, `f` its native frame
/// and its thread's frames made from number `own` on, with `pending` thrown first. What it gives is
/// what the function would.
pub(super) unsafe fn finish<L: Lang>(
    lang: &mut L, th: &mut Thread<L>, f: *mut Frame<L>, own: usize, pending: Option<(L::Value, usize, bool)>,
) -> u64 {
    let func = th.frames[own].func as usize;
    th.frames[own].want = 1;
    if L::BRANCH_FEEDBACK {
        for f in th.frames.iter().skip(own) {
            f.proto().left_loops(f.pc as usize);
        }
    }
    let top = th.jit.past(f);
    let r = thread::interpret(lang, th, own, pending);
    th.jit.top = top;
    let w = match r {
        Ok(()) => word::<L>(std::mem::take(&mut th.stack[func])),
        Err((e, _)) => {
            (*f).exception = e;
            (*f).tail.raised = 0;
            words::<L>().layout.hole
        }
    };
    leave_around(lang, th, f);
    w
}
