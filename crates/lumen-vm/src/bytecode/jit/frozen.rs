//! What a compile knows of the functions it may look into ([`Unit`]).
//!
//! IR is built on a compile thread while the functions run on theirs. What never changes of a
//! prototype is read where it is. The rest, its feedback and caches, is copied before, so that
//! building sees one state of it.
//!
//! A function is in many units and hardly changes from one to the next. What there is to find out about
//! it is kept with it ([`Looks`]) and shared by the units until it learns something else. Compile threads
//! only read that, and what they take references to is counted atomically. Everything else with a
//! reference count in a unit belongs to the unit alone. As a whole it goes to another thread, and it
//! comes back to be dropped.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use lumen_common::fasthash::{FastMap, FastSet};

use super::super::insn::{decode, Insn};
use super::super::op::Op;
use super::super::{Callee, Closure, Lang, PassedArgs, PassedCall, Proto, IC_WAYS};
use super::profile::{Home, HomeOf, Samples};
use super::translate::{self, Hints, MAX_WORDS};
use super::{
    caches, EntryReg, ExtMaker, FieldName, Given, Known, MathSite, NativeSite, NativeUse, PassSite, Pin, RecordKind, RecordMake, Sample, WordFn, CALL_WORDS,
};
use crate::exec::IcCopies;
use crate::value::VmValue;

/// Something in a prototype that the unit keeps.
pub(super) struct Lent<T: ?Sized>(*const T);

impl<T: ?Sized> Deref for Lent<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: it is part of a prototype that lives as long as the unit, and never changes.
        unsafe { &*self.0 }
    }
}

impl<T: ?Sized + std::fmt::Display> std::fmt::Display for Lent<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

/// The instructions of a function.
pub(super) trait Text<L: Lang> {
    /// The instruction at `pc`; a `NewClosure` with the pc of its first capture word for `aux2`.
    fn insn(&self, pc: usize) -> Option<Insn>;

    /// The words behind the `NewClosure` of child `k` that say what it captures.
    fn captures(&self, k: usize) -> usize;

    fn insns(&self) -> impl Iterator<Item = (usize, Insn)> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let (pc, insn) = (at, self.insn(at)?);
            at += insn.len as usize;
            Some((pc, insn))
        })
    }
}

impl<L: Lang> Text<L> for Proto<L> {
    fn insn(&self, pc: usize) -> Option<Insn> {
        Proto::insn(self, pc).map(|i| with_captures(pc, i))
    }

    fn captures(&self, k: usize) -> usize {
        self.protos[k].nupvals as usize
    }
}

fn with_captures(pc: usize, mut i: Insn) -> Insn {
    if i.op() == Some(Op::NewClosure) {
        i.aux2 = pc as u32 + 1;
    }
    i
}

/// What the one closure of a function that code is for captured, which the code has for constants.
pub(super) struct Captured<L: Lang> {
    pub values: Box<[L::Value]>,
    /// Their words in the encoding of [`IcFieldSpec::words`](super::IcFieldSpec::words), but of those
    /// that code has in another form.
    pub words: Box<[Option<u64>]>,
}

impl<L: Lang> Captured<L> {
    fn of(c: &Closure<L>) -> Captured<L> {
        let values = c.upvals.iter().cloned().collect::<Box<[_]>>();
        let words = values.iter().map(word_of::<L>).collect();
        Captured { values, words }
    }
}

/// The word of `v`, unless it is a number, a boolean or the nil value.
/// The words of what `f`, which passes calls on as `call`, has for them ([`Lang::held_call`]). It keeps them.
pub(super) fn held_words<L: Lang>(lang: &L, call: PassedCall, f: &L::Value) -> Option<Arc<[u64]>> {
    let words = L::JIT_FIELD.map(|f| f.words).filter(|w| w.layout.word_size == 8 && call.how == PassedArgs::Held)?;
    let mut held = Vec::new();
    lang.held_call(f, &mut held);
    let word = |v: &L::Value| {
        // SAFETY: a value is packed; the reference that takes is released, and `f` has its own.
        unsafe {
            let w = (words.pack)(std::ptr::from_ref(v).cast());
            (words.release)(w);
            w
        }
    };
    (held.len() >= 2).then(|| held.iter().map(word).collect())
}

fn word_of<L: Lang>(v: &L::Value) -> Option<u64> {
    if L::num(v).is_some() {
        return None;
    }
    let at = std::ptr::from_ref(v).cast::<u8>();
    // SAFETY: a `VmValue` has its tag at byte zero; the reference `pack` takes is released.
    unsafe {
        if *at == L::JIT?.nil_tag || *at == <L::Value as VmValue>::BOOL_TAG {
            return None;
        }
        let words = L::JIT_FIELD.map(|f| f.words).filter(|w| w.layout.word_size == 8)?;
        let w = (words.pack)(at);
        (words.release)(w);
        Some(w)
    }
}

/// A call whose callee code has for a constant: its word, the function and what
/// [`Lang::jit_bind`] gave for it.
pub(super) struct Settled<L: Lang> {
    pub word: u64,
    f: *const Frozen<L>,
    pub bound: Arc<[u64; CALL_WORDS]>,
}

/// What a register is taken to hold: the value of a word, or of one of a few, or an object that code makes.
#[derive(Clone)]
enum Held {
    Word(u64),
    Few(Arc<[u64]>),
    /// A constant of the function.
    Const(usize),
    Of(Arc<dyn RecordKind>),
}

impl Held {
    fn same(&self, other: &Held) -> bool {
        match (self, other) {
            (Held::Word(a), Held::Word(b)) => a == b,
            (Held::Few(a), Held::Few(b)) => a == b,
            (Held::Of(a), Held::Of(b)) => a.alike(&**b),
            _ => false,
        }
    }

    fn word(&self) -> Option<u64> {
        if let Held::Word(w) = self { Some(*w) } else { None }
    }

    /// The words of which its own is one, when those are known.
    fn words(&self) -> &[u64] {
        match self {
            Held::Word(w) => std::slice::from_ref(w),
            Held::Few(all) => all,
            _ => &[],
        }
    }

    /// The word of it in a register of `p`.
    fn word_in<L: Lang>(&self, p: &Proto<L>) -> Option<u64> {
        if let Held::Const(k) = self { word_of::<L>(p.consts.get(*k)?) } else { self.word() }
    }
}

/// Whether two calls give the registers of a function the same.
fn same_held(a: &[(usize, Held)], b: &[(usize, Held)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.0 == b.0 && a.1.same(&b.1))
}

/// What the registers are taken to hold on the way through a function.
#[derive(Default)]
struct Registers {
    held: Vec<(usize, Held)>,
    /// What a register holds from an instruction further on.
    later: Vec<(usize, usize, Held)>,
}

impl Registers {
    fn at(&self, r: usize) -> Option<&Held> {
        self.held.iter().find(|h| h.0 == r).map(|h| &h.1)
    }

    fn word(&self, r: usize) -> Option<u64> {
        self.at(r)?.word()
    }

    fn put(&mut self, r: usize, what: Held) {
        self.held.retain(|h| h.0 != r);
        self.held.push((r, what));
    }

    fn come_to(&mut self, pc: usize) {
        while let Some(k) = self.later.iter().position(|l| l.0 == pc) {
            let (_, r, what) = self.later.swap_remove(k);
            self.put(r, what);
        }
    }

    fn forget(&mut self, written: Option<Vec<(usize, usize)>>) {
        let Some(written) = written else { return self.held.clear() };
        self.held.retain(|&(r, _)| !written.iter().any(|&(first, n)| (first..first.saturating_add(n)).contains(&r)));
    }
}

/// What an instruction was found to give ([`Lang::jit_look_gives`]).
pub(super) struct Gives {
    pc: u32,
    /// The words of what registers have to hold for it.
    pub from: Vec<(usize, u64)>,
    pub what: Known,
}

/// The function that did the work of a native ([`Thread::note_stand_in`](super::super::Thread::note_stand_in)).
pub(super) struct StandIn<L: Lang> {
    f: *const Frozen<L>,
    of: *const Frozen<L>,
    /// Its value: tag and payload word, and the word of it in the encoding of words.
    pub value: (u8, u64),
    pub word: u64,
    pub closure: *const Closure<L>,
    /// The first word that calls of it are bound to.
    pub scope: u64,
    pub pin: Pin,
}

impl<L: Lang> StandIn<L> {
    pub fn function(&self) -> &Frozen<L> {
        // SAFETY: the unit has it.
        unsafe { &*self.f }
    }

    /// The function its callback was one of.
    pub fn callback(&self) -> &Frozen<L> {
        // SAFETY: as above.
        unsafe { &*self.of }
    }
}

impl<L: Lang> Settled<L> {
    pub fn function(&self) -> &Frozen<L> {
        // SAFETY: the unit has it.
        unsafe { &*self.f }
    }
}

/// A prototype as it was when the compile was asked for.
pub(super) struct Frozen<L: Lang> {
    proto: *const Proto<L>,
    /// What keeps it; none for the function that is compiled while its caller does.
    keep: Option<Rc<Proto<L>>>,
    /// Calls from the function that is compiled.
    depth: usize,
    fixed: Arc<Fixed>,
    /// Its instructions, without what a debugger put in their place.
    pub code: Lent<[u32]>,
    pub consts: Lent<[L::Value]>,
    /// Its [`Proto::label`] where someone wants to know it.
    pub name: Arc<str>,
    pub home: Arc<Home>,
    /// [`Home::worn`] as it was.
    worn: Box<[(u32, u8)]>,
    pub nparams: u8,
    pub nupvals: u8,
    pub vararg: bool,
    pub bind: bool,
    pub max_stack: u16,
    pub jit: Seen<L>,
    ics: Arc<IcCopies<L::Ic, IC_WAYS>>,
    /// `Proto::param_guards`, of the function that is compiled.
    pub guards: Box<[u64]>,
    /// `TierCounters::generation`.
    pub generation: u32,
    /// `DebugInfo::locked`.
    pub locked: bool,
    /// Installation of the direct entry, or zero without one.
    pub revision: usize,
    /// It has native code or is getting it.
    pub native: bool,
    /// It may have code that is entered on words.
    /// See `may_take_words`.
    pub on_words: u32,
    /// A fixed-arity entry is installed or being built. This is only a cost hint.
    pub packed: bool,
    pub lists: bool,
    /// Its loops run in its own code only ([`Lang::jit_apart`]).
    pub apart: bool,
    /// Whether a call of it ran.
    ran: bool,
    /// It was called again after its first compile, or more than once before.
    pub again: bool,
    /// See [`Frozen::untold`].
    pub untold: std::sync::OnceLock<Box<[usize]>>,
    /// The functions in it of which no call ran.
    idle: Box<[u32]>,
    /// What a compile of it would start from, where that is asked.
    pub hints: Option<Box<Hints>>,
    children: Vec<(u32, *const Frozen<L>)>,
    /// The constants that are functions.
    functions: Vec<(u32, *const Frozen<L>)>,
    captured: Option<Captured<L>>,
    /// By pc.
    settled: Vec<(u32, Settled<L>)>,
    /// What was found in it, first without anything that calls give it.
    walks: Vec<Arc<Walk<L>>>,
}

impl<L: Lang> Text<L> for Frozen<L> {
    fn insn(&self, pc: usize) -> Option<Insn> {
        decode::<L>(&self.code, pc).map(|i| with_captures(pc, i))
    }

    fn captures(&self, k: usize) -> usize {
        self.whole().protos[k].nupvals as usize
    }
}

fn has_run<L: Lang>(p: &Proto<L>) -> bool {
    !p.shell && p.tier.calls.get() != 0
}

impl<L: Lang> Frozen<L> {
    fn of(
        p: &Proto<L>, keep: Option<Rc<Proto<L>>>, depth: usize, looks: &Looks<L>,
        #[cfg(feature = "jit-profile")] runtime: bool,
    ) -> Frozen<L> {
        let (samples, cells, declined) = p.jit.counts();
        let (fixed, notes) = (looks.fixed.clone(), looks.notes.clone());
        let home = p.jit.home.get_or_init(HomeOf::default).0.clone();
        #[cfg(feature = "jit-profile")]
        if runtime {
            home.preload(p, &fixed.code);
        }
        Frozen {
            proto: p,
            keep,
            depth,
            code: Lent(&*fixed.code),
            fixed,
            consts: Lent(&*p.consts),
            name: if super::log_enabled() || super::log_wanted().2 || super::dump_target().is_some() { p.label().into() } else { Arc::default() },
            worn: home.worn(),
            home,
            nparams: p.nparams,
            nupvals: p.nupvals,
            vararg: p.vararg,
            bind: p.bind,
            max_stack: p.max_stack,
            jit: Seen { samples, cells, declined, notes, callees: Vec::new(), stand_ins: Vec::new(), parked: Vec::new(), several: Vec::new() },
            ics: looks.ics.clone(),
            guards: if depth == 0 { p.param_guards() } else { Box::default() },
            generation: p.tier.generation.get(),
            locked: p.debug.locked(),
            revision: if p.jit.dentry.get() == 0 { 0 } else { p.jit.revision.get() },
            native: p.jit.dentry.get() != 0 || p.jit.pending.borrow().is_some(),
            on_words: super::may_take_words(p).0,
            packed: p.jit.on_words.entry.get() != 0 || p.jit.waiting_for_words(),
            lists: super::may_take_words(p).1,
            apart: false,
            ran: has_run(p),
            again: p.jit.called_again(&p.tier),
            untold: std::sync::OnceLock::new(),
            idle: p.protos.iter().enumerate().filter(|(_, q)| !has_run(q)).map(|(k, _)| k as u32).collect(),
            hints: None,
            children: Vec::new(),
            functions: Vec::new(),
            captured: None,
            settled: Vec::new(),
            walks: Vec::new(),
        }
    }

    /// The callee has previously had to relax guards.
    pub fn has_wear(&self) -> bool {
        !self.worn.is_empty()
    }

    /// How much less the instruction at `pc` is to assume than what feedback suggests, as its guards kept
    /// failing: first it takes what else there may be, then it runs as it is.
    pub fn worn(&self, pc: usize) -> usize {
        self.worn.iter().find(|w| w.0 as usize == pc).map_or(0, |w| w.1 as usize)
    }

    /// Its address, which code is compiled to know it by.
    pub fn at(&self) -> *const Proto<L> {
        self.proto
    }

    /// The name that its constant `k` is.
    pub fn names(&self, k: usize) -> FieldName {
        FieldName::Const(self.proto.cast(), k)
    }

    /// The prototype for the hooks of the language that look at what never changes.
    pub fn whole(&self) -> &Proto<L> {
        // SAFETY: the unit keeps it.
        unsafe { &*self.proto }
    }

    /// What keeps the prototype.
    pub fn keep(&self) -> &Rc<Proto<L>> {
        self.keep.as_ref().expect("a function looked into is kept")
    }

    pub fn is_start(&self, pc: usize) -> bool {
        self.whole().is_start(pc)
    }

    /// The states the inline cache `slot` had, by its first way (see [`IcCopies::original`]).
    pub fn ic(&self, slot: usize) -> *const Cell<L::Ic> {
        self.ics.at(slot)
    }

    /// The same without the states that only the first objects of a kind have, where it had such.
    pub fn usual_ic(&self, slot: usize) -> Option<*const Cell<L::Ic>> {
        self.ics.usual(slot).map(std::ptr::from_ref)
    }

    /// The address of the inline cache itself.
    pub fn site(&self, slot: usize) -> *const Cell<L::Ic> {
        self.whole().ics.at(slot)
    }

    /// The function that its `NewClosure` of `k` makes, if building may look into it.
    pub fn child(&self, k: usize) -> Option<&Frozen<L>> {
        find(&self.children, k)
    }

    /// Whether a call of it ran.
    pub fn ran(&self) -> bool {
        self.ran
    }

    /// Whether a call of the function that its `NewClosure` of `k` makes ran.
    pub fn child_ran(&self, k: usize) -> bool {
        !self.idle.contains(&(k as u32))
    }

    /// What the closure of it that code is for captured, if that is one.
    pub fn captured(&self) -> Option<&Captured<L>> {
        self.captured.as_ref()
    }

    /// The call at `pc`, if code has its callee, the value of `word`, for a constant.
    pub fn settled(&self, pc: usize, word: u64) -> Option<&Settled<L>> {
        self.settled.iter().find(|(at, s)| *at as usize == pc && s.word == word).map(|(_, s)| s)
    }

    /// The functions that code may have for the callee of the call at `pc`.
    pub fn settled_at(&self, pc: usize) -> impl Iterator<Item = &Frozen<L>> {
        self.settled.iter().filter(move |(at, _)| *at as usize == pc).map(|(_, s)| s.function())
    }

    /// How the value of `word` passes the call at `pc` on, if it does.
    pub fn passes(&self, pc: usize, word: u64) -> Option<PassedCall> {
        self.walks.iter().flat_map(|w| &w.passes).find(|p| p.0 as usize == pc && p.1 == word).map(|p| p.2)
    }

    /// The words that what passes the call at `pc` on has for it ([`Lang::held_call`]): the value of `word`
    /// if that is known, else the one that did so before.
    pub fn held(&self, pc: usize, word: Option<u64>) -> Option<&[u64]> {
        let known = self.walks.iter().flat_map(|w| &w.helds).find(|h| Some(h.0) == word).map(|h| &*h.1);
        known.or_else(|| self.jit.passes_at(pc).filter(|p| !p.0.several)?.0.held.as_deref())
    }

    /// Whether the call at `pc` may be one that what it calls passes on.
    pub fn may_pass(&self, pc: usize) -> bool {
        self.walks.iter().flat_map(|w| &w.passes).any(|p| p.0 as usize == pc) || self.jit.passed_on(pc)
    }

    /// How the call at `pc` is passed on to a function that fills an object, when it is.
    pub fn passes_fill(&self, pc: usize) -> Option<PassedCall> {
        let known = self.walks.iter().flat_map(|w| &w.passes).find(|p| p.0 as usize == pc).map(|p| p.2);
        known.or_else(|| self.jit.passes_at(pc).map(|p| p.1)).filter(|call| call.fills.is_some())
    }

    /// What the instruction at `pc` gives for what registers hold.
    pub fn gives(&self, pc: usize) -> impl Iterator<Item = &Gives> {
        self.walks.iter().flat_map(|w| &w.gives).filter(move |g| g.pc as usize == pc)
    }

    /// [`Lang::jit_sorts`] of the instruction at `pc`.
    pub fn sorts(&self, pc: usize) -> &[(u32, Known)] {
        self.walks.iter().map(|w| L::jit_sorts(&w.look, pc)).find(|all| !all.is_empty()).unwrap_or_default()
    }

    /// [`Lang::jit_own_key`] of the instruction at `pc`.
    pub fn own_key(&self, pc: usize) -> Option<(u8, usize)> {
        at(&self.fixed.own_keys, pc).copied()
    }


    /// The call at `pc` of the function that fills an object.
    pub fn filling(&self, pc: usize) -> Option<&Settled<L>> {
        self.settled.iter().find(|(at, _)| *at as usize == pc).map(|(_, s)| s)
    }

    /// The object that the instruction `i` at `pc` makes ([`Lang::jit_record`]).
    pub fn record(&self, pc: usize, i: &Insn) -> Option<RecordMake<L>> {
        if i.op().is_some() {
            return None;
        }
        match self.walks.iter().find_map(|w| at(&w.makes, pc)) {
            Some(make) => Some(make.clone()),
            None => L::jit_record(self.whole(), pc, i, self.jit.maker_at(pc + i.len as usize - 1)),
        }
    }

    /// What the instruction `i` at `pc` does and calls when it has a native make an object.
    pub fn native_maker(&self, pc: usize, i: &Insn) -> Option<(ExtMaker, NativeSite, WordFn)> {
        let x = if i.op().is_none() { L::jit_ext_maker(i)? } else { return None };
        let (site, f) = self.jit.word_at(pc + i.len as usize - 1)?;
        (f.least..=f.args).contains(&x.count).then_some((x, site, f))
    }

    /// The function that constant `k` is.
    pub fn function(&self, k: usize) -> Option<&Frozen<L>> {
        find(&self.functions, k)
    }
}

fn own_key<L: Lang>(p: &Proto<L>, i: &Insn) -> Option<(u8, usize)> {
    matches!(i.op().is_none().then(|| L::jit_ext(i)), Some(super::ExtJit::Own { .. })).then(|| L::jit_own_key(p, i))?
}

/// What `list` has for `k`.
fn at<T>(list: &[(u32, T)], k: usize) -> Option<&T> {
    list.iter().find(|x| x.0 as usize == k).map(|x| &x.1)
}

fn find<L: Lang>(list: &[(u32, *const Frozen<L>)], k: usize) -> Option<&Frozen<L>> {
    // SAFETY: the unit has all functions its functions refer to, at fixed addresses.
    at(list, k).map(|&f| unsafe { &*f })
}

/// What never changes of a prototype, but takes time to read.
struct Fixed {
    code: Box<[u32]>,
    /// [`Lang::jit_own_key`] of the instructions with one, by pc.
    own_keys: Vec<(u32, (u8, usize))>,
}

/// What the calls of a function did so far (see [`ProtoJit`](super::ProtoJit)), by the last words of the
/// instructions.
pub(super) struct Notes<L: Lang> {
    /// `ProtoJit::noted` as it was for them.
    pub(super) noted: u32,
    pub(super) natives: Vec<NativeSite>,
    pub(super) passes: Vec<PassSite>,
    pub(super) math: Vec<MathSite>,
    /// The calls of natives only that have nothing to run in place.
    pub(super) only_natives: Vec<u32>,
    pub(super) makers: Vec<(u32, Pin)>,
    pub(super) callees: Vec<(u32, Weak<Proto<L>>)>,
    /// Those of calls that had a few.
    pub(super) several: Vec<(u32, Vec<Weak<Proto<L>>>)>,
    /// The functions that did the work of natives, with the prototypes of the callbacks.
    pub(super) stand_ins: Vec<(u32, Option<Pin>, Weak<Proto<L>>)>,
}

/// A body created by a call but entered by a step. Only the saved method
/// is pinned. The guard checks the actual closure and its protocol at runtime.
pub(super) struct Parked<L: Lang> {
    body: *const Frozen<L>,
    pub spec: super::Suspension,
    pub next: u64,
    pub pin: Pin,
}

impl<L: Lang> Parked<L> {
    pub fn body(&self) -> &Frozen<L> {
        // SAFETY: the unit keeps every referred prototype.
        unsafe { &*self.body }
    }
}

/// The feedback of a function (see [`ProtoJit`](super::ProtoJit)).
pub(super) struct Seen<L: Lang> {
    /// Per word, empty while there are none.
    pub(super) samples: Box<[Sample]>,
    /// The samples themselves.
    cells: *const Cell<Sample>,
    declined: Box<[u8]>,
    notes: Arc<Notes<L>>,
    callees: Vec<(u32, *const Frozen<L>)>,
    stand_ins: Vec<(u32, StandIn<L>)>,
    parked: Vec<(u32, Parked<L>)>,
    several: Vec<(u32, Vec<*const Frozen<L>>)>,
}

impl<L: Lang> Samples for Seen<L> {
    fn feedback(&self, last: usize) -> Sample {
        self.samples.get(last).copied().unwrap_or(0)
    }
}

impl<L: Lang> Seen<L> {
    /// Whether the fast way of the instruction ending at `last` declined so often that code for a
    /// loop with it needs its slow way.
    pub fn often_slow(&self, last: usize) -> bool {
        self.declined.get(last).is_some_and(|&n| n >= super::OFTEN_SLOW)
    }

    /// How much was known of the calls: see `ProtoJit::noted`.
    pub fn noted(&self) -> u32 {
        self.notes.noted
    }

    /// The native every call so far of the instruction ending at `last` ran.
    pub fn native_at(&self, last: usize) -> Option<NativeSite> {
        self.notes.natives.iter().find(|m| m.last as usize == last).cloned()
    }

    /// What passed every call so far of the instruction ending at `last` on, and how.
    pub fn passes_at(&self, last: usize) -> Option<(&PassSite, PassedCall)> {
        self.notes.passes.iter().find(|p| p.last as usize == last).and_then(|p| Some((p, p.call?)))
    }

    /// Whether calls of the instruction ending at `last` were passed on.
    pub fn passed_on(&self, last: usize) -> bool {
        self.notes.passes.iter().any(|p| p.last as usize == last)
    }

    /// Whether the instruction ending at `last` called only natives that have nothing to run in place.
    pub fn only_natives(&self, last: usize) -> bool {
        self.notes.only_natives.contains(&(last as u32))
    }

    /// [`Seen::native_at`] for one that works on words.
    pub fn word_at(&self, last: usize) -> Option<(NativeSite, WordFn)> {
        let site = self.native_at(last)?;
        let NativeUse::Word(f) = site.what else { return None };
        Some((site, f))
    }

    /// What every object so far of the instruction ending at `last` was made by, as
    /// `ProtoJit::note_maker` got it.
    pub fn maker_at(&self, last: usize) -> Option<&Pin> {
        at(&self.notes.makers, last)
    }

    /// The sample itself of the instruction ending at `last`.
    pub fn cell(&self, last: usize) -> Option<*const Cell<Sample>> {
        // SAFETY: there are as many as in `samples`.
        (last < self.samples.len()).then(|| unsafe { self.cells.add(last) })
    }

    /// The math function every call so far of the instruction ending at `last` ran.
    pub fn math_at(&self, last: usize) -> Option<MathSite> {
        self.notes.math.iter().find(|m| m.last as usize == last).cloned()
    }

    /// The one prototype the call instruction ending at `last` entered.
    pub fn callee_at(&self, last: usize) -> Option<&Frozen<L>> {
        find(&self.callees, last)
    }

    /// The function that did the work of the native that the call instruction ending at `last` ran.
    pub fn stand_in_at(&self, last: usize) -> Option<&StandIn<L>> {
        at(&self.stand_ins, last)
    }

    pub fn parked_at(&self, last: usize) -> Option<&Parked<L>> {
        at(&self.parked, last)
    }

    /// The few prototypes that the call instruction ending at `last` entered.
    pub fn several_at(&self, last: usize) -> Option<impl Iterator<Item = &Frozen<L>>> {
        // SAFETY: as in `find`.
        Some(at(&self.several, last)?.iter().map(|&q| unsafe { &*q }))
    }
}

/// Whether `a` and `b` are the same value.
fn same<V: VmValue>(a: &V, b: &V) -> bool {
    super::words_of(a) == super::words_of(b)
}

/// How often the functions are looked at until what is taken for given of what they read agrees with
/// what they write. The last time nothing is.
const MOST_LOOKS: usize = 4;

/// Maximum number of distinct functions reached by splitting one call or field read by sort.
pub(super) const MOST_WAYS: usize = 4;

/// The code words of a function too long to run in place that are looked into all the same: what
/// it does at first may.
const NEAR: usize = 2 * MAX_WORDS;

/// How often the functions of a unit are looked at for what a call gives them.
const MOST_GIVEN: usize = 64;

/// How many units take over what was found in a function before it is looked at again: more may be found.
const MOST_USES: u32 = 64;

/// The walks through a function that are kept. They differ in what calls give it.
const MOST_WALKS: usize = 8;

/// What was found out about a function, for every unit with it.
struct Looks<L: Lang> {
    fixed: Arc<Fixed>,
    /// `ProtoJit::noted` as it was for `notes`.
    noted: u32,
    notes: Arc<Notes<L>>,
    ics: Arc<IcCopies<L::Ic, IC_WAYS>>,
    /// With how many units took each over.
    walks: Vec<(Arc<Walk<L>>, u32)>,
}

impl<L: Lang> Looks<L> {
    fn of(p: &Proto<L>) -> Looks<L> {
        let mut code: Box<[u32]> = p.code[..].into();
        p.debug.originals(&mut code);
        let own_keys = p.insns().filter_map(|(pc, i)| Some((pc as u32, own_key(p, &i)?))).collect();
        Looks {
            fixed: Arc::new(Fixed { code, own_keys }),
            noted: p.jit.noted.get(),
            notes: Arc::new(p.jit.notes()),
            ics: Arc::new(IcCopies::new(&p.ics)),
            walks: Vec::new(),
        }
    }

    /// Take over what `p` learnt since. What was found before is old then.
    fn renew(&mut self, p: &Proto<L>) {
        let noted = p.jit.noted.get();
        if self.noted != noted {
            (self.noted, self.notes) = (noted, Arc::new(p.jit.notes()));
            self.walks.clear();
        }
        if !self.ics.covers(&p.ics) {
            self.ics = Arc::new(IcCopies::new(&p.ics));
            self.walks.clear();
        }
    }

    /// What a walk for the same found, if it holds.
    fn walk(&mut self, lang: &L, p: &Proto<L>, of: &Aim<'_, L>) -> Option<Arc<Walk<L>>> {
        let k = self.walks.iter().position(|(w, _)| w.is_for(of))?;
        let (walk, uses) = &mut self.walks[k];
        if *uses == MOST_USES || walk.epoch != of.epoch || !walk.given.lives() || !lang.jit_still(&walk.look, p) {
            self.walks.remove(k);
            return None;
        }
        *uses += 1;
        Some(walk.clone())
    }

    fn keep(&mut self, walk: Arc<Walk<L>>, of: &Aim<'_, L>) {
        self.walks.retain(|(w, _)| !w.is_for(of));
        if self.walks.len() == MOST_WALKS {
            self.walks.remove(self.walks.iter().position(|(w, _)| !w.held.is_empty()).unwrap_or(0));
        }
        self.walks.push((walk, 0));
    }
}

/// Where a prototype has its [`Looks`].
pub(super) trait Shelf: Any {
    /// Drop them unless a unit asked for them since the last time. Whether there are any.
    fn tidy(&self) -> bool;

    fn clear(&self);
}

struct Shelved<L: Lang> {
    looks: RefCell<Option<Looks<L>>>,
    used: Cell<bool>,
}

impl<L: Lang> Shelf for Shelved<L> {
    fn tidy(&self) -> bool {
        let used = self.used.take();
        if !used {
            self.clear();
        }
        used
    }

    fn clear(&self) {
        let looks = self.looks.take();
        drop(looks);
    }
}

/// How many prototypes have looks before those that no unit asks for are dropped.
const MOST_SHELVES: usize = 256;

thread_local! {
    /// The shelves with something on them, and how many it takes to tidy them.
    static SHELVES: RefCell<(Vec<Weak<dyn Shelf>>, usize)> = const { RefCell::new((Vec::new(), MOST_SHELVES)) };
}

fn tidy() {
    let due = |(all, most): &mut (Vec<Weak<dyn Shelf>>, usize)| if all.len() > *most { std::mem::take(all) } else { Vec::new() };
    let mut all = SHELVES.with_borrow_mut(due);
    if !all.is_empty() {
        all.retain(|s| s.upgrade().is_some_and(|s| s.tidy()));
        SHELVES.with_borrow_mut(|(to, most)| {
            *most = MOST_SHELVES.max(2 * all.len());
            to.append(&mut all);
        });
    }
}

/// Drop what was found out about all functions of the thread. It keeps values.
pub(super) fn forget_looks() {
    // An engine can go while its thread ends, after the shelves did.
    let all = SHELVES.try_with(|s| std::mem::take(&mut s.borrow_mut().0)).unwrap_or_default();
    all.iter().filter_map(Weak::upgrade).for_each(|s| s.clear());
}

/// `f` of the looks of `p`.
fn with_looks<L: Lang, R>(p: &Proto<L>, f: impl FnOnce(&mut Looks<L>) -> R) -> R {
    let new = || Rc::new(Shelved::<L> { looks: RefCell::new(None), used: Cell::new(false) }) as Rc<dyn Shelf>;
    let shelf = p.jit.looks.borrow_mut().get_or_insert_with(new).clone();
    let shelved = (&*shelf as &dyn Any).downcast_ref::<Shelved<L>>().expect("of the language of the prototype");
    shelved.used.set(true);
    let mut looks = shelved.looks.borrow_mut();
    if looks.is_none() {
        SHELVES.with_borrow_mut(|(all, _)| all.push(Rc::downgrade(&shelf)));
    }
    f(looks.get_or_insert_with(|| Looks::of(p)))
}

/// What a function is walked through for.
struct Aim<'a, L: Lang> {
    /// The code words that are looked at.
    near: usize,
    captured: Option<&'a Captured<L>>,
    /// What a call gives its registers.
    held: &'a [(usize, Held)],
    /// `Lang::jit_call_epoch`.
    epoch: u32,
}

/// What a walk through a function found ([`Walker`]), which is so in all units with it as long as `given`
/// holds.
pub struct Walk<L: Lang> {
    near: usize,
    captured: Option<Box<[Option<u64>]>>,
    held: Box<[(usize, Held)]>,
    epoch: u32,
    given: Arc<Given<L>>,
    look: L::JitLook,
    /// The words that code has for constants, whose values `given` keeps.
    known: Vec<u64>,
    /// Those of cells that code writes without telling.
    varies: Vec<u64>,
    /// The functions that it makes and that its constants are.
    children: Vec<u32>,
    functions: Vec<(u32, Weak<Proto<L>>)>,
    calls: Vec<Called<L>>,
    /// The calls that a value of this word passes on, by pc.
    passes: Vec<(u32, u64, PassedCall)>,
    /// What those have for it ([`Lang::held_call`]), by that word.
    helds: Vec<(u64, Arc<[u64]>)>,
    /// What instructions were read to give, by pc.
    gave: Vec<(u32, Held)>,
    gives: Vec<Gives>,
    /// What [`Lang::jit_look_new`] gave, by pc.
    makes: Vec<(u32, RecordMake<L>)>,
}

/// A call of the value of `word`.
struct Called<L: Lang> {
    pc: u32,
    word: u64,
    function: Weak<Proto<L>>,
    bound: Arc<[u64; CALL_WORDS]>,
    /// What it gives the registers of the function.
    gives: Arc<[(usize, Held)]>,
}

impl<L: Lang> Walk<L> {
    /// What the language found.
    pub fn look(&self) -> &L::JitLook {
        &self.look
    }

    fn is_for(&self, of: &Aim<'_, L>) -> bool {
        self.near == of.near && self.captured.as_deref() == of.captured.map(|c| &*c.words) && same_held(&self.held, of.held)
    }
}

/// The value of `word`, which something keeps.
fn value_of<L: Lang>(word: u64) -> Option<L::Value> {
    let words = L::JIT_FIELD.map(|f| f.words)?;
    let mut v = std::mem::MaybeUninit::<L::Value>::uninit();
    // SAFETY: the word is of a live value.
    Some(unsafe {
        (words.unpack)(word, v.as_mut_ptr().cast());
        v.assume_init()
    })
}

/// Goes through a function for the calls in it, what they call and what it reads.
struct Walker<'a, L: Lang> {
    lang: &'a mut L,
    p: &'a Proto<L>,
    notes: &'a Notes<L>,
    captured: Option<&'a Captured<L>>,
    /// What was found without anything that a call gives it: only what that adds is looked for.
    first: Option<&'a Walk<L>>,
    /// The values of the words that are known.
    values: FastMap<u64, L::Value>,
    found: Walk<L>,
}

impl<L: Lang> Walker<'_, L> {
    /// Code will know the value of `word`, which something keeps.
    fn know(&mut self, word: u64) {
        if self.values.contains_key(&word) {
            return;
        }
        if let Some(v) = value_of::<L>(word) {
            self.found.given.keep(v.clone());
            self.found.known.push(word);
            self.values.insert(word, v);
        }
    }

    /// The word of what the closure that the code is for captured at `k`.
    fn captured(&mut self, k: usize) -> Option<u64> {
        let word = *self.captured?.words.get(k)?;
        word.inspect(|&word| self.know(word))
    }

    /// Look at the instruction `i` at `pc`, whose object is the value of `object`.
    fn look(&mut self, pc: usize, i: &Insn, object: Option<u64>) -> Option<Known> {
        self.lang.jit_look(&mut self.found.look, self.p, pc, i, object)
    }

    /// What the `GetField` `i` at `pc` reads from what is `on`, if that is known.
    fn look_field(&mut self, pc: usize, i: &Insn, on: Option<Held>) -> Option<Held> {
        let what = if let Some(Held::Of(kind)) = &on {
            if self.first.is_none() {
                self.look(pc, i, None);
            }
            kind.inherits(std::ptr::from_ref(&self.found.look).cast(), FieldName::Const(std::ptr::from_ref(self.p).cast(), i.k()))
        } else {
            self.look(pc, i, on.as_ref().and_then(Held::word))
        };
        let mut all: Vec<Known> = what.into_iter().collect();
        if all.is_empty() {
            for &(_, what) in L::jit_sorts(&self.found.look, pc) {
                if !all.contains(&what) {
                    all.push(what);
                }
            }
        }
        if all.len() <= MOST_WAYS && all.iter().all(|what| matches!(what, Known::Getter(_))) {
            for &what in &all {
                let Known::Getter(word) = what else { unreachable!() };
                self.know(word);
                self.settle((pc, pc + i.len as usize - 1), word, &|n| on.clone().filter(|_| n == 0), 0);
            }
        }
        let words: Arc<[u64]> = all.into_iter().map(Known::word).collect::<Option<_>>()?;
        match words[..] {
            [] => None,
            [word] => Some(Held::Word(word)),
            _ => Some(Held::Few(words)),
        }
    }

    fn walk(mut self) -> Walk<L> {
        let (p, first, near) = (self.p, self.first.is_none(), self.found.near);
        let mut held = Registers { held: self.found.held.to_vec(), ..Registers::default() };
        for word in self.found.held.iter().filter_map(|h| h.1.word()).collect::<Vec<_>>() {
            self.know(word);
        }
        for (pc, i) in p.insns().take_while(|&(pc, _)| pc < near) {
            held.come_to(pc);
            let moves = match i.op() {
                Some(Op::Move) => Some((i.a(), i.b())),
                None => match L::jit_ext(&i) {
                    super::ExtJit::Move { dst, src, .. } => Some((dst.into(), src.into())),
                    _ => None,
                },
                _ => None,
            };
            if let Some((to, from)) = moves {
                match held.at(from).cloned() {
                    Some(what) => held.put(to, what),
                    None => held.forget(Some(vec![(to, 1)])),
                }
                continue;
            }
            let got = match i.op() {
                Some(Op::Call) => {
                    self.call(pc, &i, &held);
                    None
                }
                Some(Op::GetField) if first || matches!(held.at(i.b()), Some(Held::Of(_) | Held::Word(_))) => {
                    self.look_field(pc, &i, held.at(i.b()).cloned())
                }
                Some(_) if !first => self.first.and_then(|w| at(&w.gave, pc)).cloned(),
                Some(Op::NewClosure) => {
                    let child = &p.protos[i.du()];
                    if L::CALL_FEEDBACK && !child.shell && child.code.len() <= NEAR {
                        self.found.children.push(i.du() as u32);
                    }
                    self.look(pc, &i, None);
                    None
                }
                Some(Op::NewCell) => {
                    self.look(pc, &i, None);
                    None
                }
                Some(Op::LoadK | Op::LoadKX) => {
                    let at = if i.op() == Some(Op::LoadK) { i.du() } else { i.aux as usize };
                    if let Some(Callee::Closure(c)) = p.consts.get(at).map(L::callee) {
                        self.found.functions.push((at as u32, Rc::downgrade(&c.proto)));
                    }
                    None
                }
                Some(Op::GetUpval) => self.captured(i.b()).map(Held::Word),
                Some(op @ (Op::GetUpvalCell | Op::SetUpvalCell)) => match self.captured(i.b()) {
                    Some(cell) => {
                        if op == Op::SetUpvalCell {
                            self.found.varies.push(cell);
                        }
                        self.look(pc, &i, Some(cell)).and_then(Known::word).map(Held::Word)
                    }
                    None => None,
                },
                Some(Op::GetGlobal | Op::SetGlobal | Op::SetField) => self.look(pc, &i, None).and_then(Known::word).map(Held::Word),
                None => {
                    self.make(pc, &i, &mut held);
                    self.gives(pc, &i, &held).map(Held::Word)
                }
                _ => None,
            };
            held.forget(translate::written::<L>(&i).map(|w| w.to_vec()));
            if i.op() == Some(Op::LoadK) {
                held.put(i.a(), Held::Const(i.du()));
            }
            if let Some(what) = got {
                what.words().iter().for_each(|&word| self.know(word));
                if first {
                    self.found.gave.push((pc as u32, what.clone()));
                }
                held.put(i.a(), what);
            }
        }
        self.found
    }

    /// The instruction `i` of the language at `pc`, which may make an object.
    fn make(&mut self, pc: usize, i: &Insn, held: &mut Registers) {
        let next = pc + i.len as usize;
        let of = |r: usize| held.word(r);
        let given = L::jit_ext_words(i).and_then(|x| of(x.from[1].into()));
        let known = self.first.and_then(|w| at(&w.makes, pc)).map(|make| (None, make.clone()));
        let made = known.or_else(|| {
            let by = at(&self.notes.makers, next - 1);
            let made = self.lang.jit_look_new(&mut self.found.look, (self.p, pc), i, &of, by);
            made.map(|(word, make)| (Some(word), make))
        });
        if let Some((word, make)) = made {
            if let Some(at) = make.next {
                held.later.push((at, make.dst.into(), Held::Of(make.of.clone())));
            }
            if let Some(word) = word {
                self.know(word);
                self.found.makes.push((pc as u32, make.clone()));
            }
            let filling = |w: &Walk<L>| w.calls.iter().find(|c| c.pc as usize == next).map(|c| c.word);
            let word = word.or_else(|| self.first.and_then(filling));
            if let Some((fill, word)) = make.fill.zip(word) {
                self.know(word);
                let gives = |n: usize| if n == 0 { Some(Held::Of(make.of.clone())) } else { held.at(make.dst as usize + n).cloned() };
                self.settle((fill.call, fill.call), word, &gives, make.clears.into());
            }
        }
        if self.first.is_none() {
            self.look(pc, i, given);
        }
    }

    /// The word that the instruction `i` of the language at `pc` gives for what the registers hold before
    /// it, if that is known.
    fn gives(&mut self, pc: usize, i: &Insn, held: &Registers) -> Option<u64> {
        let asked = RefCell::new(Vec::new());
        let what = self.lang.jit_look_gives(&mut self.found.look, self.p, i, &|r| {
            let word = held.at(r)?.word_in::<L>(self.p)?;
            asked.borrow_mut().push((r, word));
            Some(word)
        })?;
        self.found.gives.push(Gives { pc: pc as u32, from: asked.into_inner(), what });
        if let Known::Word(word) = what { Some(word) } else { None }
    }

    /// The call `i` at `pc`, with what the registers hold before it.
    fn call(&mut self, pc: usize, i: &Insn, held: &Registers) {
        let (a, last) = (i.a(), pc + i.len as usize - 1);
        let nargs = i.b().saturating_sub(1);
        // The receiver is below the function.
        let place = |k: usize| if k == 0 { a.checked_sub(1).filter(|_| L::CALL_RECEIVER) } else { (k <= nargs).then_some(a + k) };
        let known = match held.at(a) {
            Some(Held::Const(k)) => self.p.consts.get(*k).and_then(|f| Some((word_of::<L>(f)?, self.lang.passes_call(f)?))),
            f => f.and_then(Held::word).and_then(|w| Some((w, self.lang.passes_call(self.values.get(&w)?)?))),
        };
        let seen = || self.notes.passes.iter().find(|p| p.last as usize == last).filter(|p| p.call.is_some());
        let mut words = None;
        if let Some((word, call)) = known {
            self.found.passes.push((pc as u32, word, call));
            words = value_of::<L>(word).and_then(|f| held_words(self.lang, call, &f));
            self.found.helds.extend(words.clone().map(|words| (word, words)));
        } else if let Some(p) = seen() {
            words = p.held.clone();
        }
        // They are the same as long as what has them is.
        words.iter().flat_map(|all| all.iter()).for_each(|&w| self.know(w));
        let call = known.map(|x| x.1).or_else(|| seen()?.call);
        let get = |k: usize| held.at(place(k)?).cloned();
        let gives = |n: usize| match call {
            None => get(n),
            Some(PassedCall { how: PassedArgs::Held, .. }) => {
                let words = words.as_deref()?;
                words.get(1 + n).map(|&w| Held::Word(w)).or_else(|| get((n + 3).checked_sub(words.len())?))
            }
            Some(call) if n == 0 => get(call.receiver.into()),
            Some(call) => get(call.args as usize + n - 1).filter(|_| call.how == PassedArgs::Each),
        };
        let callee = match call {
            Some(PassedCall { how: PassedArgs::Held, .. }) => words.as_ref().map(|all| Held::Word(all[0])),
            Some(call) => get(call.callee.into()),
            None => held.at(a).cloned(),
        };
        let count = match call {
            Some(PassedCall { how: PassedArgs::Held, .. }) => nargs + words.as_ref().map_or(0, |all| all.len() - 2),
            call => (nargs + 1).saturating_sub(call.map_or(1, |call| call.args.into())),
        };
        for &word in callee.iter().flat_map(Held::words) {
            self.settle((pc, last), word, &gives, count);
        }
        let called = self.notes.natives.iter().filter(|n| n.last as usize == last).find_map(|n| match n.what {
            NativeUse::Each(_) => Some(1),
            NativeUse::Body(call) => Some(1 + usize::from(call.callback)),
            _ => None,
        });
        if let Some(callback) = called {
            if let Some(word) = gives(callback).and_then(|f| f.word()) {
                self.settle((pc, last), word, &|_| None, 0);
            }
        }
    }

    /// The call at `pc` whose callee is the value of `word`. `gives`: what its receiver, 0, and its arguments
    /// are taken to be, of which it has so many.
    fn settle(&mut self, (pc, last): (usize, usize), word: u64, gives: &dyn Fn(usize) -> Option<Held>, count: usize) {
        let Some(v) = self.values.get(&word) else { return };
        let Callee::Closure(c) = L::callee(v) else { return };
        let seen = at(&self.notes.callees, last).and_then(Weak::upgrade);
        let q = seen.filter(|q| Rc::ptr_eq(q, &c.proto) || Rc::ptr_eq(q, &c.proto.base())).unwrap_or_else(|| c.proto.clone());
        let bound = Arc::new(self.lang.jit_bind(v, self.p, pc));
        let entry = |r: usize| match L::jit_entry_reg(&q, r, count) {
            EntryReg::Arg(n) => gives(1 + n),
            EntryReg::Receiver | EntryReg::ReceiverTagged(_) => gives(0),
            _ => None,
        };
        // (A constant is one of this function.)
        let entry = |r: usize| entry(r).filter(|what| !matches!(what, Held::Const(_)));
        let some = !q.vararg && !q.bind && (0..=count).any(|n| gives(n).is_some());
        let gives = (0..if some { q.max_stack as usize } else { 0 }).filter_map(|r| Some((r, entry(r)?))).collect();
        self.found.calls.push(Called { pc: pc as u32, word, function: Rc::downgrade(&q), bound, gives });
    }
}

/// A function that is compiled and those that building may look into.
pub(super) struct Unit<L: Lang> {
    /// Only live JIT requests consult persistent feedback. Compiling a
    /// standalone image from independent decodes must be reproducible.
    #[cfg(feature = "jit-profile")]
    runtime: bool,
    /// The function first.
    all: Vec<Box<Frozen<L>>>,
    known: FastMap<*const Proto<L>, usize>,
    /// The values behind the words that code has for constants.
    values: FastMap<u64, L::Value>,
    /// The words of the cells that code writes without telling.
    varies: FastSet<u64>,
    /// `Lang::jit_call_epoch` as it was; 0 where that it stays is part of `given`.
    pub epoch: u32,
    /// What the code rests on, besides what was found in the functions whose instructions it has.
    pub given: Arc<Given<L>>,
    /// What [`Lang::jit_bind`] gave for the function, when the code is for one alone.
    pub own: Option<Rc<[u64; CALL_WORDS]>>,
    /// [`Lang::jit_apart`].
    apart: bool,
    /// What calls give the registers of functions, by index of the function.
    given_to: Vec<(usize, Arc<[(usize, Held)]>)>,
    pub view: L::JitView,
}

impl<L: Lang> Unit<L> {
    /// `p` alone, for code that rests on nothing it did.
    pub fn alone(p: &Proto<L>) -> Unit<L> {
        let mut unit = Unit::of(true);
        unit.add(p, None, 0);
        unit
    }

    fn of(bare: bool) -> Unit<L> {
        Unit {
            #[cfg(feature = "jit-profile")]
            runtime: false,
            all: Vec::new(),
            known: FastMap::default(),
            values: FastMap::default(),
            varies: FastSet::default(),
            epoch: 0,
            given: Given::new(bare),
            own: None,
            apart: false,
            given_to: Vec::new(),
            view: Default::default(),
        }
    }

    /// `func`: the function that the code is asked for by, which it is for alone when it has the only
    /// closure of `p`.
    pub fn new(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, func: &L::Value) -> Unit<L> {
        tidy();
        let only = match L::callee(func) {
            Callee::Closure(c) if keep.is_some() && std::ptr::eq(&*c.proto, p) && p.closures.get() == 1 => Some(func),
            _ => None,
        };
        for _ in 1..MOST_LOOKS {
            let unit = Unit::looked(lang, p, keep.clone(), only, false);
            if unit.given.holds() && unit.walks().all(|w| w.given.holds()) {
                return unit;
            }
        }
        Unit::looked(lang, p, keep, only, true)
    }

    /// [`Unit::new`], which code of its own may contradict: what it takes for given it may write as well.
    /// `bare`: nothing is taken for given.
    fn looked(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, only: Option<&L::Value>, bare: bool) -> Unit<L> {
        let mut unit = Unit::of(bare);
        #[cfg(feature = "jit-profile")]
        { unit.runtime = true; }
        unit.apart = lang.jit_apart();
        unit.view = lang.jit_view(unit.given.clone());
        let at = lang.jit_call_epoch();
        // SAFETY: it lives as long as the language.
        let epoch = unsafe { at.as_ref() }.copied().unwrap_or(0);
        if !at.is_null() && !unit.given.flag().is_some_and(|flag| crate::heap::rely_at(at as usize, flag)) {
            unit.epoch = epoch;
        }
        unit.add(p, keep, 0);
        // Without a flag the code looks at the number of closures itself.
        let alone = |flag| crate::heap::rely_at(p.closures.as_ptr() as usize, flag);
        if let Some(func) = only.filter(|_| unit.given.flag().is_none_or(alone)) {
            if let Callee::Closure(c) = L::callee(func) {
                unit.own = Some(Rc::new(lang.jit_bind(func, p, 0)));
                unit.capture(0, c);
            }
        }
        let (mut seen, mut given) = (0, 0);
        loop {
            if seen < unit.all.len() {
                unit.look(lang, seen, epoch);
                seen += 1;
            } else if let Some((k, held)) = unit.given_to.get(given).cloned() {
                unit.walk(lang, k, &held, epoch);
                given += 1;
            } else {
                break;
            }
        }
        lang.jit_looked(&mut unit.view);
        unit
    }

    pub fn root(&self) -> &Frozen<L> {
        &self.all[0]
    }

    fn walks(&self) -> impl Iterator<Item = &Walk<L>> {
        self.all.iter().flat_map(|f| &f.walks).map(|w| &**w)
    }

    /// Have what the unit takes for given hold only as long as what was found in its functions does, on
    /// the thread of the functions. What its code has to keep for that.
    pub fn rest(&self) -> Vec<Arc<Given<L>>> {
        let mut all = vec![self.given.clone()];
        for walk in self.walks() {
            self.given.rest_on(&walk.given);
            all.push(walk.given.clone());
        }
        all
    }

    /// The index of `p` in the unit.
    fn add(&mut self, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, depth: usize) -> usize {
        if let Some(&k) = self.known.get(&std::ptr::from_ref(p)) {
            let known = &mut self.all[k];
            if known.keep.is_none() {
                known.keep = keep;
            }
            return k;
        }
        let k = self.all.len();
        self.known.insert(p, k);
        let mut f = with_looks(p, |looks| {
            looks.renew(p);
            Box::new(Frozen::of(
                p, keep, depth, looks,
                #[cfg(feature = "jit-profile")]
                self.runtime,
            ))
        });
        f.apart = self.apart && depth != 0;
        if depth == 1 && translate::splices(&f) {
            f.hints = Some(Box::new(p.jit.hints(Vec::new(), None, 0, p.native_requested(), false)));
        }
        self.all.push(f);
        k
    }

    /// The function `q`, which one with calls of `depth` before it refers to.
    fn refer(&mut self, q: Rc<Proto<L>>, depth: usize) -> *const Frozen<L> {
        let k = self.add(&q.clone(), Some(q), depth + 1);
        &*self.all[k]
    }

    /// The code of function `k` is for closure `c`.
    fn capture(&mut self, k: usize, c: &Closure<L>) {
        let captured = self.all[k].captured.insert(Captured::of(c));
        for (word, v) in captured.words.iter().zip(&captured.values) {
            if let Some(word) = *word {
                self.values.insert(word, v.clone());
            }
        }
    }

    /// The value of the word `word`, which code has for a constant: it stays what it is, and alive.
    pub fn value(&self, word: u64) -> Option<&L::Value> {
        self.values.get(&word)
    }

    /// Whether `cell` is the word of a cell of which nobody takes the value for given.
    pub fn varies(&self, cell: u64) -> bool {
        self.varies.contains(&cell)
    }

    /// A call that a walk through function `k` found, whose callee code has for a constant.
    fn settle(&mut self, k: usize, call: &Called<L>) {
        let (Some(q), Some(v)) = (call.function.upgrade(), self.values.get(&call.word).cloned()) else { return };
        let Callee::Closure(c) = L::callee(&v) else { return };
        let at = self.add(&q.clone(), Some(q), self.all[k].depth + 1);
        let known = |(of, gives): &(usize, Arc<[(usize, Held)]>)| *of == at && same_held(gives, &call.gives);
        if !call.gives.is_empty() && self.given_to.len() < MOST_GIVEN && !self.given_to.iter().any(known) {
            self.given_to.push((at, call.gives.clone()));
        }
        if self.all[k].settled(call.pc as usize, call.word).is_some() {
            return;
        }
        match self.all[at].captured() {
            // It is for the closure looked at first.
            Some(first) if !std::iter::zip(&first.values, c.upvals.iter()).all(|(a, b)| same(a, b)) => return,
            Some(_) => {}
            None if at == 0 => return,
            None => self.capture(at, c),
        }
        let f: *const Frozen<L> = &*self.all[at];
        self.all[k].settled.push((call.pc, Settled { word: call.word, f, bound: call.bound.clone() }));
    }

    /// The code words of function `k` that are looked into; none when it does not run in place.
    fn near(&self, k: usize) -> Option<usize> {
        let f = &self.all[k];
        if !translate::nests(f, f.depth) || f.depth != 0 && (f.vararg || f.bind) {
            return None;
        }
        Some(if f.depth == 0 || f.code.len() <= MAX_WORDS { usize::MAX } else { NEAR })
    }

    /// Add what function `k` of the unit refers to.
    fn look(&mut self, lang: &mut L, k: usize, epoch: u32) {
        let Some(near) = self.near(k) else { return };
        let (p, depth, notes) = (self.all[k].proto, self.all[k].depth, self.all[k].jit.notes.clone());
        // SAFETY: the unit keeps it, or its caller does.
        let p = unsafe { &*p };
        for (last, q) in &notes.callees {
            if let Some(q) = q.upgrade().filter(|_| (*last as usize) < near) {
                let q = self.refer(q, depth);
                self.all[k].jit.callees.push((*last, q));
            }
        }
        for (last, pin, of) in &notes.stand_ins {
            let Some(of) = of.upgrade().filter(|_| (*last as usize) < near) else { continue };
            let Some(pin) = pin else {
                let Some((spec, method)) = lang.jit_suspension(&of) else { continue };
                let Some(next) = word_of::<L>(&method) else { continue };
                let parked = Parked { body: self.refer(of, depth), spec, next, pin: caches::pin::<L>(vec![method]) };
                self.all[k].jit.parked.push((*last, parked));
                continue;
            };
            let Some(v) = caches::pinned::<L>(pin) else { continue };
            let (Callee::Closure(c), Some(word)) = (L::callee(&v), word_of::<L>(&v)) else { continue };
            let stand = StandIn {
                f: self.refer(c.proto.clone(), depth),
                of: self.refer(of, depth),
                value: super::words_of(&v),
                word,
                closure: c,
                scope: lang.jit_bind(&v, p, *last as usize)[0],
                pin: pin.clone(),
            };
            self.all[k].jit.stand_ins.push((*last, stand));
        }
        for (last, of) in &notes.several {
            let all = of.iter().map(Weak::upgrade).collect::<Option<Vec<_>>>();
            if let Some(all) = all.filter(|_| L::JIT_FUNCTION.is_some() && (*last as usize) < near) {
                let all = all.into_iter().map(|q| self.refer(q, depth)).collect();
                self.all[k].jit.several.push((*last, all));
            }
        }
        self.walk(lang, k, &[], epoch);
    }

    /// Take over what there is to find in function `k`, whose registers a call gives `held`.
    fn walk(&mut self, lang: &mut L, k: usize, held: &[(usize, Held)], epoch: u32) {
        let Some(near) = self.near(k) else { return };
        let f = &self.all[k];
        // SAFETY: as in `Unit::look`.
        let p = unsafe { &*f.proto };
        let of = Aim { near, captured: f.captured(), held, epoch };
        let bare = self.given.flag().is_none();
        // The function itself is compiled for what is known of it now.
        let old = if bare || k == 0 && held.is_empty() { None } else { with_looks(p, |looks| looks.walk(lang, p, &of)) };
        let walk = old.unwrap_or_else(|| {
            let given = Given::new(bare);
            let found = Walk {
                near,
                captured: of.captured.map(|c| c.words.clone()),
                held: held.into(),
                epoch,
                look: lang.jit_look_at(given.clone()),
                given,
                known: Vec::new(),
                varies: Vec::new(),
                children: Vec::new(),
                functions: Vec::new(),
                calls: Vec::new(),
                passes: Vec::new(),
                helds: Vec::new(),
                gave: Vec::new(),
                gives: Vec::new(),
                makes: Vec::new(),
            };
            let first = f.walks.first().filter(|_| !held.is_empty()).map(|w| &**w);
            let walker = Walker { lang: &mut *lang, p, notes: &f.jit.notes, captured: of.captured, first, values: FastMap::default(), found };
            let walk = Arc::new(walker.walk());
            if !bare {
                with_looks(p, |looks| looks.keep(walk.clone(), &of));
            }
            walk
        });
        self.take(lang, k, walk);
    }

    /// `walk` is one through function `k`.
    fn take(&mut self, lang: &mut L, k: usize, walk: Arc<Walk<L>>) {
        let (p, depth) = (self.all[k].proto, self.all[k].depth);
        // SAFETY: as in `Unit::look`.
        let p = unsafe { &*p };
        for &word in &walk.known {
            if let std::collections::hash_map::Entry::Vacant(e) = self.values.entry(word) {
                value_of::<L>(word).map(|v| e.insert(v));
            }
        }
        self.varies.extend(&walk.varies);
        for &at in &walk.children {
            let q = self.refer(p.protos[at as usize].clone(), depth);
            self.all[k].children.push((at, q));
        }
        for (at, q) in &walk.functions {
            if let Some(q) = q.upgrade() {
                let q = self.refer(q, depth);
                self.all[k].functions.push((*at, q));
            }
        }
        for call in &walk.calls {
            self.settle(k, call);
        }
        lang.jit_saw(&mut self.view, p, &walk);
        self.all[k].walks.push(walk);
    }
}
