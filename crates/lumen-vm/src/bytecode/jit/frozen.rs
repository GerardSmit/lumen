//! What a compile knows of the functions it may look into ([`Unit`]).
//!
//! IR is built on a compile thread while the functions run on theirs. What never changes of a
//! prototype is read where it is. The rest, its feedback and caches, is copied before, so that
//! building sees one state of it. Everything with a reference count in a unit belongs to the unit
//! alone: as a whole it goes to another thread, and it comes back to be dropped.

use std::cell::Cell;
use std::ops::Deref;
use std::rc::Rc;

use lumen_common::fasthash::{FastMap, FastSet};

use super::super::insn::{decode, Insn};
use super::super::op::Op;
use super::super::{Callee, Closure, Lang, PassedArgs, PassedCall, Proto, IC_WAYS};
use super::profile::Samples;
use super::translate::{self, Hints, MAX_DEPTH, MAX_WORDS};
use super::{caches, EntryReg, Given, MathSite, NativeSite, NativeUse, PassSite, RecordKind, RecordMake, Sample, WordFn, CALL_WORDS};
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
        let values = c.upvals.clone();
        let words = values.iter().map(word_of::<L>).collect();
        Captured { values, words }
    }
}

/// The word of `v`, unless it is a number, a boolean or the nil value.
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
    pub bound: Rc<[u64; CALL_WORDS]>,
}

/// What a register is taken to hold: the value of a word, or an object that code makes.
#[derive(Clone)]
enum Held {
    Word(u64),
    Of(Rc<dyn RecordKind>),
}

impl Held {
    fn same(&self, other: &Held) -> bool {
        match (self, other) {
            (Held::Word(a), Held::Word(b)) => a == b,
            (Held::Of(a), Held::Of(b)) => a.alike(&**b),
            _ => false,
        }
    }

    fn word(&self) -> Option<u64> {
        if let Held::Word(w) = self { Some(*w) } else { None }
    }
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
    pub pin: Rc<dyn std::any::Any>,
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
    pub code: Box<[u32]>,
    pub consts: Lent<[L::Value]>,
    /// Its [`Proto::label`] where someone wants to know it.
    pub name: Box<str>,
    pub nparams: u8,
    pub nupvals: u8,
    pub vararg: bool,
    pub bind: bool,
    pub max_stack: u16,
    pub jit: Seen<L>,
    ics: IcCopies<L::Ic, IC_WAYS>,
    /// `Proto::param_guards`, of the function that is compiled.
    pub guards: Box<[u64]>,
    /// `TierCounters::generation`.
    pub generation: u32,
    /// `DebugInfo::locked`.
    pub locked: bool,
    /// `ProtoJit::dentry`.
    pub entry: usize,
    /// It has native code or is getting it.
    pub native: bool,
    /// It may have code that is entered on words.
    pub on_words: bool,
    /// Its loops run in its own code only ([`Lang::jit_apart`]).
    pub apart: bool,
    /// What a compile of it would start from, where that is asked.
    pub hints: Option<Box<Hints>>,
    children: Vec<(u32, *const Frozen<L>)>,
    /// The constants that are functions.
    functions: Vec<(u32, *const Frozen<L>)>,
    captured: Option<Captured<L>>,
    /// By pc.
    settled: Vec<(u32, Settled<L>)>,
    /// The calls that a value of this word passes on, by pc.
    passes: Vec<(u32, u64, PassedCall)>,
    /// The words of the values that instructions were read to give, by pc.
    gave: Vec<(u32, u64)>,
    /// What [`Lang::jit_look_new`] gave, by pc.
    makes: Vec<(u32, RecordMake<L>)>,
    /// [`Lang::jit_own_key`] of the instructions with one, by pc.
    own_keys: Vec<(u32, (u8, usize))>,
}

impl<L: Lang> Text<L> for Frozen<L> {
    fn insn(&self, pc: usize) -> Option<Insn> {
        decode::<L>(&self.code, pc).map(|i| with_captures(pc, i))
    }

    fn captures(&self, k: usize) -> usize {
        self.whole().protos[k].nupvals as usize
    }
}

impl<L: Lang> Frozen<L> {
    fn of(p: &Proto<L>, keep: Option<Rc<Proto<L>>>, depth: usize) -> Frozen<L> {
        let mut code: Box<[u32]> = p.code[..].into();
        p.debug.originals(&mut code);
        Frozen {
            proto: p,
            keep,
            depth,
            code,
            consts: Lent(&*p.consts),
            name: if super::log_enabled() || super::dump_target().is_some() { p.label().into() } else { Box::default() },
            nparams: p.nparams,
            nupvals: p.nupvals,
            vararg: p.vararg,
            bind: p.bind,
            max_stack: p.max_stack,
            jit: p.jit.seen(),
            ics: IcCopies::new(&p.ics),
            guards: if depth == 0 { p.param_guards() } else { Box::default() },
            generation: p.tier.generation.get(),
            locked: p.debug.locked(),
            entry: p.jit.dentry.get(),
            native: p.jit.dentry.get() != 0 || p.jit.pending.borrow().is_some(),
            on_words: super::may_take_words(p),
            apart: false,
            hints: None,
            children: Vec::new(),
            functions: Vec::new(),
            captured: None,
            settled: Vec::new(),
            passes: Vec::new(),
            gave: Vec::new(),
            makes: Vec::new(),
            own_keys: p.insns().filter_map(|(pc, i)| Some((pc as u32, own_key(p, &i)?))).collect(),
        }
    }

    /// Its address, which code is compiled to know it by.
    pub fn at(&self) -> *const Proto<L> {
        self.proto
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

    /// The address of the inline cache itself.
    pub fn site(&self, slot: usize) -> *const Cell<L::Ic> {
        self.whole().ics.at(slot)
    }

    /// The function that its `NewClosure` of `k` makes, if building may look into it.
    pub fn child(&self, k: usize) -> Option<&Frozen<L>> {
        find(&self.children, k)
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
        self.passes.iter().find(|p| p.0 as usize == pc && p.1 == word).map(|p| p.2)
    }

    /// Whether the call at `pc` may be one that what it calls passes on.
    pub fn may_pass(&self, pc: usize) -> bool {
        self.passes.iter().any(|p| p.0 as usize == pc) || self.jit.passed_on(pc)
    }

    /// [`Lang::jit_own_key`] of the instruction at `pc`.
    pub fn own_key(&self, pc: usize) -> Option<(u8, usize)> {
        self.own_keys.iter().find(|k| k.0 as usize == pc).map(|k| k.1)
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
        match self.makes.iter().find(|m| m.0 as usize == pc) {
            Some((_, make)) => Some(make.clone()),
            None => L::jit_record(self.whole(), pc, i, self.jit.maker_at(pc + i.len as usize - 1)),
        }
    }

    /// The function that constant `k` is.
    pub fn function(&self, k: usize) -> Option<&Frozen<L>> {
        find(&self.functions, k)
    }
}

fn own_key<L: Lang>(p: &Proto<L>, i: &Insn) -> Option<(u8, usize)> {
    matches!(i.op().is_none().then(|| L::jit_ext(i)), Some(super::ExtJit::Own { .. })).then(|| L::jit_own_key(p, i))?
}

fn find<L: Lang>(list: &[(u32, *const Frozen<L>)], k: usize) -> Option<&Frozen<L>> {
    let &(_, f) = list.iter().find(|(at, _)| *at as usize == k)?;
    // SAFETY: the unit has all functions its functions refer to, at fixed addresses.
    Some(unsafe { &*f })
}

/// The feedback of a function (see [`ProtoJit`](super::ProtoJit)).
pub(super) struct Seen<L: Lang> {
    /// Per word, empty while there are none.
    pub(super) samples: Box<[Sample]>,
    /// The samples themselves.
    pub(super) cells: *const Cell<Sample>,
    pub(super) declined: Box<[u8]>,
    pub(super) natives: Vec<NativeSite>,
    pub(super) passes: Vec<PassSite>,
    pub(super) math: Vec<MathSite>,
    pub(super) callees: Vec<(u32, *const Frozen<L>)>,
    pub(super) stand_ins: Vec<(u32, StandIn<L>)>,
    /// Those of calls that had a few.
    pub(super) several: Vec<(u32, Vec<*const Frozen<L>>)>,
    /// The calls, by their last word, of natives only that have nothing to run in place.
    pub(super) only_natives: Vec<u32>,
    pub(super) makers: Vec<(u32, Rc<dyn std::any::Any>)>,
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

    /// The native every call so far of the instruction ending at `last` ran.
    pub fn native_at(&self, last: usize) -> Option<NativeSite> {
        self.natives.iter().find(|m| m.last as usize == last).cloned()
    }

    /// What passed every call so far of the instruction ending at `last` on, and how.
    pub fn passes_at(&self, last: usize) -> Option<(&PassSite, PassedCall)> {
        self.passes.iter().find(|p| p.last as usize == last).and_then(|p| Some((p, p.call?)))
    }

    /// Whether calls of the instruction ending at `last` were passed on.
    pub fn passed_on(&self, last: usize) -> bool {
        self.passes.iter().any(|p| p.last as usize == last)
    }

    /// Whether the instruction ending at `last` called only natives that have nothing to run in place.
    pub fn only_natives(&self, last: usize) -> bool {
        self.only_natives.contains(&(last as u32))
    }

    /// [`Seen::native_at`] for one that works on words.
    pub fn word_at(&self, last: usize) -> Option<(NativeSite, WordFn)> {
        let site = self.native_at(last)?;
        let NativeUse::Word(f) = site.what else { return None };
        Some((site, f))
    }

    /// What every object so far of the instruction ending at `last` was made by, as
    /// `ProtoJit::note_maker` got it, in an `Rc` of the unit's own.
    pub fn maker_at(&self, last: usize) -> Option<&Rc<dyn std::any::Any>> {
        self.makers.iter().find(|m| m.0 as usize == last).map(|m| &m.1)
    }

    /// The sample itself of the instruction ending at `last`.
    pub fn cell(&self, last: usize) -> Option<*const Cell<Sample>> {
        // SAFETY: there are as many as in `samples`.
        (last < self.samples.len()).then(|| unsafe { self.cells.add(last) })
    }

    /// The math function every call so far of the instruction ending at `last` ran.
    pub fn math_at(&self, last: usize) -> Option<MathSite> {
        self.math.iter().find(|m| m.last as usize == last).cloned()
    }

    /// The one prototype the call instruction ending at `last` entered.
    pub fn callee_at(&self, last: usize) -> Option<&Frozen<L>> {
        find(&self.callees, last)
    }

    /// The function that did the work of the native that the call instruction ending at `last` ran.
    pub fn stand_in_at(&self, last: usize) -> Option<&StandIn<L>> {
        self.stand_ins.iter().find(|s| s.0 as usize == last).map(|s| &s.1)
    }

    /// The few prototypes that the call instruction ending at `last` entered.
    pub fn several_at(&self, last: usize) -> Option<impl Iterator<Item = &Frozen<L>>> {
        let (_, all) = self.several.iter().find(|s| s.0 as usize == last)?;
        // SAFETY: as in `find`.
        Some(all.iter().map(|&q| unsafe { &*q }))
    }
}

/// Whether `a` and `b` are the same value.
fn same<V: VmValue>(a: &V, b: &V) -> bool {
    super::words_of(a) == super::words_of(b)
}

/// How often the functions are looked at until what is taken for given of what they read agrees with
/// what they write. The last time nothing is.
const MOST_LOOKS: usize = 4;

/// The code words of a function too long to run in place that are looked into all the same: what
/// it does at first may.
const NEAR: usize = 2 * MAX_WORDS;

/// How often the functions of a unit are looked at for what a call gives them.
const MOST_GIVEN: usize = 64;

/// A function that is compiled and those that building may look into.
pub(super) struct Unit<L: Lang> {
    /// The function first.
    all: Vec<Box<Frozen<L>>>,
    known: FastMap<*const Proto<L>, usize>,
    /// The values behind the words that code has for constants.
    values: FastMap<u64, L::Value>,
    /// The words of the cells that code writes without telling.
    varies: FastSet<u64>,
    /// `Lang::jit_call_epoch` as it was; 0 where that it stays is part of `given`.
    pub epoch: u32,
    /// What the code rests on.
    pub given: Rc<Given<L>>,
    /// What [`Lang::jit_bind`] gave for the function, when the code is for one alone.
    pub own: Option<Rc<[u64; CALL_WORDS]>>,
    /// [`Lang::jit_apart`].
    apart: bool,
    /// What calls give the registers of functions, by index of the function.
    given_to: Vec<(usize, Vec<(usize, Held)>)>,
    pub view: L::JitView,
}

impl<L: Lang> Unit<L> {
    /// `p` alone, for code that rests on nothing it did.
    pub fn alone(p: &Proto<L>) -> Unit<L> {
        let mut unit = Unit::of(p, true);
        unit.add(p, None, 0);
        unit
    }

    fn of(p: &Proto<L>, bare: bool) -> Unit<L> {
        Unit {
            all: Vec::new(),
            known: FastMap::default(),
            values: FastMap::default(),
            varies: FastSet::default(),
            epoch: 0,
            given: Rc::new(Given::new(p, bare)),
            own: None,
            apart: false,
            given_to: Vec::new(),
            view: Default::default(),
        }
    }

    /// `func`: the function that the code is asked for by, which it is for alone when it has the only
    /// closure of `p`.
    pub fn new(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, func: &L::Value) -> Unit<L> {
        let only = match L::callee(func) {
            Callee::Closure(c) if keep.is_some() && std::ptr::eq(&*c.proto, p) && p.closures.get() == 1 => Some(func),
            _ => None,
        };
        for _ in 1..MOST_LOOKS {
            let unit = Unit::looked(lang, p, keep.clone(), only, false);
            if unit.given.holds() {
                return unit;
            }
        }
        Unit::looked(lang, p, keep, only, true)
    }

    /// [`Unit::new`], which code of its own may contradict: what it takes for given it may write as well.
    /// `bare`: nothing is taken for given.
    fn looked(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, only: Option<&L::Value>, bare: bool) -> Unit<L> {
        let mut unit = Unit::of(p, bare);
        unit.apart = lang.jit_apart();
        unit.view = lang.jit_view(unit.given.clone());
        let epoch = lang.jit_call_epoch();
        if !epoch.is_null() && !unit.given.flag().is_some_and(|flag| crate::heap::rely_at(epoch as usize, flag)) {
            // SAFETY: it lives as long as the language.
            unit.epoch = unsafe { *epoch };
        }
        unit.add(p, keep, 0);
        if let Some((Callee::Closure(c), func)) = only.map(|f| (L::callee(f), f)) {
            unit.own = Some(Rc::new(lang.jit_bind(func, p, 0)));
            if let Some(flag) = unit.given.flag() {
                crate::heap::rely_at(p.closures.as_ptr() as usize, flag);
            }
            unit.capture(0, c);
        }
        let (mut seen, mut given) = (0, 0);
        loop {
            if seen < unit.all.len() {
                unit.look(lang, seen);
                seen += 1;
            } else if let Some((k, held)) = unit.given_to.get(given).cloned() {
                unit.walk(lang, k, Registers { held, ..Registers::default() }, false);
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

    fn add(&mut self, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, depth: usize) -> *const Frozen<L> {
        if let Some(&k) = self.known.get(&std::ptr::from_ref(p)) {
            let known = &mut self.all[k];
            if known.keep.is_none() {
                known.keep = keep;
            }
            return &**known;
        }
        self.known.insert(p, self.all.len());
        let mut f = Box::new(Frozen::of(p, keep, depth));
        f.apart = self.apart && depth != 0;
        if depth == 1 && translate::splices(&f) {
            f.hints = Some(Box::new(p.jit.hints(Vec::new(), None, 0, p.native_requested(), false)));
        }
        self.all.push(f);
        &**self.all.last().expect("just added")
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

    /// Code will know the value of `word`, which something keeps.
    fn know(&mut self, word: u64) {
        let Some(words) = L::JIT_FIELD.map(|f| f.words) else { return };
        self.values.entry(word).or_insert_with(|| {
            let mut v = std::mem::MaybeUninit::<L::Value>::uninit();
            // SAFETY: the word is of a live value.
            unsafe {
                (words.unpack)(word, v.as_mut_ptr().cast());
                v.assume_init()
            }
        });
    }

    /// The call at `pc` of `p`, function `k`, whose callee is the value of `word`. `gives`: what its receiver,
    /// 0, and its arguments are taken to be, of which it has so many.
    fn settle(
        &mut self, lang: &mut L, (k, p): (usize, &Proto<L>), (pc, last): (usize, usize), word: u64, gives: &dyn Fn(usize) -> Option<Held>, count: usize,
    ) {
        let Some(v) = self.values.get(&word).cloned() else { return };
        let v = &v;
        let Callee::Closure(c) = L::callee(v) else { return };
        let seen = self.all[k].jit.callee_at(last).map(|f| f.keep().clone());
        let q = seen.filter(|q| Rc::ptr_eq(q, &c.proto) || Rc::ptr_eq(q, &c.proto.base())).unwrap_or_else(|| c.proto.clone());
        let bound = Rc::new(lang.jit_bind(v, p, pc));
        let f = self.add(&q.clone(), Some(q), self.all[k].depth + 1);
        // SAFETY: as in `find`.
        let at = self.known[&unsafe { (*f).at() }];
        self.give(at, gives, count);
        if self.all[k].settled(pc, word).is_some() {
            return;
        }
        match self.all[at].captured() {
            // It is for the closure looked at first.
            Some(first) if !std::iter::zip(&first.values, &c.upvals).all(|(a, b)| same(a, b)) => return,
            Some(_) => {}
            None if at == 0 => return,
            None => self.capture(at, c),
        }
        self.all[k].settled.push((pc as u32, Settled { word, f, bound }));
    }

    /// Have function `k` looked at for a call that gives it what `gives` says ([`Unit::settle`]).
    fn give(&mut self, k: usize, gives: &dyn Fn(usize) -> Option<Held>, count: usize) {
        let f = &self.all[k];
        if self.given_to.len() == MOST_GIVEN || f.vararg || f.bind {
            return;
        }
        let entry = |r: usize| match L::jit_entry_reg(f.whole(), r, count) {
            EntryReg::Arg(n) => gives(1 + n),
            EntryReg::Receiver | EntryReg::ReceiverTagged(_) => gives(0),
            _ => None,
        };
        let held: Vec<(usize, Held)> = (0..f.max_stack as usize).filter_map(|r| Some((r, entry(r)?))).collect();
        let same = |other: &[(usize, Held)]| other.len() == held.len() && other.iter().zip(&held).all(|(a, b)| a.0 == b.0 && a.1.same(&b.1));
        if !held.is_empty() && !self.given_to.iter().any(|(of, other)| *of == k && same(other)) {
            self.given_to.push((k, held));
        }
    }

    /// The code words of function `k` that are looked into; none when it does not run in place.
    fn near(&self, k: usize) -> Option<usize> {
        let f = &self.all[k];
        if f.depth >= MAX_DEPTH || f.depth != 0 && (f.vararg || f.bind) {
            return None;
        }
        Some(if f.depth == 0 || f.code.len() <= MAX_WORDS { usize::MAX } else { NEAR })
    }

    /// Add what function `k` of the unit refers to.
    fn look(&mut self, lang: &mut L, k: usize) {
        let Some(near) = self.near(k) else { return };
        let (p, inner) = (self.all[k].proto, self.all[k].depth + 1);
        // SAFETY: the unit keeps it, or its caller does.
        let p = unsafe { &*p };
        for (last, q) in p.jit.callees::<L>() {
            if (last as usize) < near {
                let q = self.add(&q.clone(), Some(q), inner);
                self.all[k].jit.callees.push((last, q));
            }
        }
        for (last, pin, of) in p.jit.stand_ins::<L>() {
            let Some(v) = caches::pinned::<L>(&pin).filter(|_| (last as usize) < near) else { continue };
            let (Callee::Closure(c), Some(word)) = (L::callee(&v), word_of::<L>(&v)) else { continue };
            let stand = StandIn {
                f: self.add(&c.proto, Some(c.proto.clone()), inner),
                of: self.add(&of.clone(), Some(of), inner),
                value: super::words_of(&v),
                word,
                closure: c,
                scope: lang.jit_bind(&v, p, last as usize)[0],
                pin: Rc::new(pin),
            };
            self.all[k].jit.stand_ins.push((last, stand));
        }
        for (last, of) in p.jit.several::<L>() {
            if L::JIT_FUNCTION.is_some() && (last as usize) < near {
                let of = of.into_iter().map(|q| self.add(&q.clone(), Some(q), inner)).collect();
                self.all[k].jit.several.push((last, of));
            }
        }
        self.walk(lang, k, Registers::default(), true);
    }

    /// Go through function `k`, whose registers hold `held` at first, for the calls in it and what they
    /// call. `first`: nothing was read of it yet.
    fn walk(&mut self, lang: &mut L, k: usize, mut held: Registers, first: bool) {
        let Some(near) = self.near(k) else { return };
        let (p, inner) = (self.all[k].proto, self.all[k].depth + 1);
        // SAFETY: as in `Unit::look`.
        let p = unsafe { &*p };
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
            let of = |r: usize| held.word(r);
            let got = match i.op() {
                Some(Op::Call) => {
                    self.look_call(lang, (k, p), (pc, &i), &held);
                    None
                }
                Some(Op::GetField) if !first && held.at(i.b()).is_some() => match held.at(i.b()) {
                    Some(Held::Of(kind)) => kind.inherits(std::ptr::from_ref(&self.view).cast(), std::ptr::from_ref(p).cast(), i.k()),
                    _ => lang.jit_look(&mut self.view, p, pc, &i, of(i.b())),
                },
                Some(_) if !first => self.all[k].gave.iter().find(|g| g.0 as usize == pc).map(|g| g.1),
                Some(Op::NewClosure) => {
                    let child = &p.protos[i.du()];
                    if L::CALL_FEEDBACK && !child.shell && child.code.len() <= NEAR {
                        let q = self.add(child, Some(child.clone()), inner);
                        self.all[k].children.push((i.du() as u32, q));
                    }
                    None
                }
                Some(Op::LoadK | Op::LoadKX) => {
                    let at = if i.op() == Some(Op::LoadK) { i.du() } else { i.aux as usize };
                    if let Some(Callee::Closure(c)) = p.consts.get(at).map(L::callee) {
                        let q = self.add(&c.proto, Some(c.proto.clone()), inner);
                        self.all[k].functions.push((at as u32, q));
                    }
                    None
                }
                Some(Op::GetUpval) => self.all[k].captured().and_then(|c| *c.words.get(i.b())?),
                Some(op @ (Op::GetUpvalCell | Op::SetUpvalCell)) => match self.all[k].captured().and_then(|c| *c.words.get(i.b())?) {
                    Some(cell) => {
                        if op == Op::SetUpvalCell {
                            self.varies.insert(cell);
                        }
                        lang.jit_look(&mut self.view, p, pc, &i, Some(cell))
                    }
                    None => None,
                },
                Some(Op::GetGlobal | Op::SetGlobal | Op::SetField) => lang.jit_look(&mut self.view, p, pc, &i, None),
                Some(Op::GetField) => lang.jit_look(&mut self.view, p, pc, &i, of(i.b())),
                None => {
                    let given = L::jit_ext_words(&i).and_then(|x| of(x.from[1].into()));
                    let known = self.all[k].makes.iter().find(|m| m.0 as usize == pc).map(|m| (None, m.1.clone()));
                    let by = self.all[k].jit.maker_at(pc + i.len as usize - 1);
                    let made = known.or_else(|| lang.jit_look_new(&mut self.view, (p, pc), &i, &of, by).map(|(word, make)| (Some(word), make)));
                    if let Some((word, make)) = made {
                        if let Some(at) = make.next {
                            held.later.push((at, make.dst.into(), Held::Of(make.of.clone())));
                        }
                        if let Some(word) = word {
                            self.know(word);
                            self.all[k].makes.push((pc as u32, make.clone()));
                        }
                        let word = word.or_else(|| self.all[k].filling(pc + i.len as usize).map(|s| s.word));
                        if let Some((fill, word)) = make.fill.zip(word) {
                            let gives = |n: usize| if n == 0 { Some(Held::Of(make.of.clone())) } else { held.at(make.dst as usize + n).cloned() };
                            self.settle(lang, (k, p), (fill.call, fill.call), word, &gives, make.clears.into());
                        }
                    }
                    if first {
                        lang.jit_look(&mut self.view, p, pc, &i, given);
                    }
                    None
                }
                _ => None,
            };
            held.forget(translate::written::<L>(&i).map(|w| w.to_vec()));
            if let Some(word) = got {
                self.know(word);
                held.put(i.a(), Held::Word(word));
                if first {
                    self.all[k].gave.push((pc as u32, word));
                }
            }
        }
    }

    /// The call `i` at `pc` of `p`, function `k`, with what the registers hold before it.
    fn look_call(&mut self, lang: &mut L, (k, p): (usize, &Proto<L>), (pc, i): (usize, &Insn), held: &Registers) {
        let (a, last) = (i.a(), pc + i.len as usize - 1);
        let nargs = i.b().saturating_sub(1);
        // The receiver is below the function.
        let place = |k: usize| if k == 0 { a.checked_sub(1).filter(|_| L::CALL_RECEIVER) } else { (k <= nargs).then_some(a + k) };
        let known = held.word(a).and_then(|w| Some((w, lang.passes_call(self.values.get(&w)?)?)));
        if let Some((word, call)) = known.filter(|&(word, _)| self.all[k].passes(pc, word).is_none()) {
            self.all[k].passes.push((pc as u32, word, call));
        }
        let call = known.map(|x| x.1).or_else(|| self.all[k].jit.passes_at(last).map(|x| x.1));
        let get = |k: usize| held.at(place(k)?).cloned();
        let gives = |n: usize| match call {
            None => get(n),
            Some(call) if n == 0 => get(call.receiver.into()),
            Some(call) => get(call.args as usize + n - 1).filter(|_| call.how == PassedArgs::Each),
        };
        let callee = call.map_or_else(|| held.at(a).cloned(), |call| get(call.callee.into()));
        if let Some(word) = callee.and_then(|f| f.word()) {
            self.settle(lang, (k, p), (pc, last), word, &gives, (nargs + 1).saturating_sub(call.map_or(1, |call| call.args.into())));
        }
        // A native may call its first argument.
        if matches!(self.all[k].jit.native_at(last), Some(NativeSite { what: NativeUse::Each(_), .. })) {
            if let Some(word) = gives(1).and_then(|f| f.word()) {
                self.settle(lang, (k, p), (pc, last), word, &|_| None, 0);
            }
        }
    }
}
