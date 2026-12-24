//! What a compile knows of the functions it may look into ([`Unit`]).
//!
//! IR is built on a compile thread while the functions run on theirs. What never changes of a
//! prototype is read where it is. The rest, its feedback and caches, is copied before, so that
//! building sees one state of it. Everything with a reference count in a unit belongs to the unit
//! alone: as a whole it goes to another thread, and it comes back to be dropped.

use std::cell::Cell;
use std::ops::Deref;
use std::rc::Rc;

use lumen_common::fasthash::FastMap;

use super::super::insn::{decode, op_of, Insn};
use super::super::op::Op;
use super::super::run::tail_wants;
use super::super::{Callee, Closure, Lang, Proto, IC_WAYS};
use super::profile::Samples;
use super::translate::{self, Hints, MAX_DEPTH, MAX_WORDS};
use super::{MathSite, NativeSite, NativeUse, Sample, WordFn, CALL_WORDS};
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
        Proto::insn(self, pc)
    }

    fn captures(&self, k: usize) -> usize {
        self.protos[k].nupvals as usize
    }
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
    /// Its words, with tail calls that keep the frame ([`tail_wants`]) as calls.
    pub code: Box<[u32]>,
    /// Where those tail calls are.
    tails: Box<[u32]>,
    pub consts: Lent<[L::Value]>,
    pub name: Lent<str>,
    pub nparams: u8,
    pub nupvals: u8,
    pub vararg: bool,
    pub bind: bool,
    pub max_stack: u16,
    pub jit: Seen<L>,
    ics: IcCopies<L::Ic, IC_WAYS>,
    /// [`Proto::regions`].
    pub regions: Option<std::sync::Arc<crate::bytecode::Regions>>,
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
    /// What a compile of it would start from, where that is asked.
    pub hints: Option<Box<Hints>>,
    children: Vec<(u32, *const Frozen<L>)>,
    /// The constants that are functions.
    functions: Vec<(u32, *const Frozen<L>)>,
    captured: Option<Captured<L>>,
    /// By pc.
    settled: Vec<(u32, Settled<L>)>,
}

impl<L: Lang> Text<L> for Frozen<L> {
    fn insn(&self, pc: usize) -> Option<Insn> {
        decode::<L>(&self.code, pc)
    }

    fn captures(&self, k: usize) -> usize {
        self.whole().protos[k].nupvals as usize
    }
}

impl<L: Lang> Frozen<L> {
    fn of(p: &Proto<L>, keep: Option<Rc<Proto<L>>>, depth: usize) -> Frozen<L> {
        let mut code: Box<[u32]> = p.code[..].into();
        p.debug.originals(&mut code);
        let tails = keep_frames(p, &mut code);
        Frozen {
            proto: p,
            keep,
            depth,
            code,
            tails,
            consts: Lent(&*p.consts),
            name: Lent(&*p.name),
            nparams: p.nparams,
            nupvals: p.nupvals,
            vararg: p.vararg,
            bind: p.bind,
            max_stack: p.max_stack,
            jit: p.jit.seen(),
            ics: IcCopies::new(&p.ics),
            regions: p.regions().cloned(),
            guards: if depth == 0 { p.param_guards() } else { Box::default() },
            generation: p.tier.generation.get(),
            locked: p.debug.locked(),
            entry: p.jit.dentry.get(),
            native: p.jit.dentry.get() != 0 || p.jit.pending.borrow().is_some(),
            hints: None,
            children: Vec::new(),
            functions: Vec::new(),
            captured: None,
            settled: Vec::new(),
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

    /// Whether the call at `pc` is a tail call, which only a shallow stack keeps the frame of.
    pub fn is_tail(&self, pc: usize) -> bool {
        self.tails.binary_search(&(pc as u32)).is_ok()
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

    /// The function that constant `k` is.
    pub fn function(&self, k: usize) -> Option<&Frozen<L>> {
        find(&self.functions, k)
    }
}

/// Make the tail calls of `p` that keep the frame while the stack is shallow calls: where they are.
fn keep_frames<L: Lang>(p: &Proto<L>, code: &mut [u32]) -> Box<[u32]> {
    if !code.iter().any(|&w| op_of(w) == Op::TailCall as u8) {
        return Box::default();
    }
    let calls = p.insns().filter(|(_, i)| i.op() == Some(Op::TailCall) && i.b() != 0 && i.c() == 0).map(|(pc, _)| pc);
    let kept = calls.filter(|&pc| match tail_wants(code, pc + 1) {
        Some(n) if n < 255 => {
            code[pc] = u32::from(Op::Call as u8) | code[pc] & 0x00ff_ff00 | (n as u32 + 1) << 24;
            true
        }
        _ => false,
    });
    kept.map(|pc| pc as u32).collect()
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
    /// [`ProtoJit::first`](super::ProtoJit).
    pub(super) first: Box<[u16]>,
    pub(super) declined: Box<[u8]>,
    pub(super) natives: Vec<NativeSite>,
    pub(super) math: Vec<MathSite>,
    pub(super) callees: Vec<(u32, *const Frozen<L>)>,
}

impl<L: Lang> Samples for Seen<L> {
    fn feedback(&self, last: usize) -> Sample {
        self.samples.get(last).copied().unwrap_or(0)
    }

    fn first(&self, last: usize) -> u16 {
        self.first.get(last).copied().unwrap_or(0)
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

    /// [`Seen::native_at`] for one that works on words.
    pub fn word_at(&self, last: usize) -> Option<(NativeSite, WordFn)> {
        let site = self.native_at(last)?;
        let NativeUse::Word(f) = site.what else { return None };
        Some((site, f))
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
}

/// Whether `a` and `b` are the same value.
fn same<V: VmValue>(a: &V, b: &V) -> bool {
    super::words_of(a) == super::words_of(b)
}

/// The code words of a function too long to run in place that are looked into all the same: what
/// it does at first may.
const NEAR: usize = 2 * MAX_WORDS;

/// Whether building has a use for a function of so many code words, called so deep: one that is too
/// long to run in place may still do so in part, and few of those far down do.
fn worth(words: usize, depth: usize) -> bool {
    match depth {
        0..=2 => true,
        3 => words <= MAX_WORDS,
        _ => depth < MAX_DEPTH && words <= MAX_WORDS / 3,
    }
}

/// The code words looked at for what they refer to, those of the function itself and its nearest
/// callees first. Building has no use for all of a large tree of calls.
const LOOKED: usize = 3000;

/// A function that is compiled and those that building may look into.
pub(super) struct Unit<L: Lang> {
    /// The function first.
    all: Vec<Box<Frozen<L>>>,
    known: FastMap<*const Proto<L>, usize>,
    /// The values behind the words that are captured, or that a place is expected to go on holding.
    values: FastMap<u64, *const L::Value>,
    /// The latter.
    held: Vec<Box<L::Value>>,
    /// `Lang::jit_call_epoch` as it was.
    pub epoch: u32,
    pub view: L::JitView,
}

impl<L: Lang> Unit<L> {
    /// `p` alone, for code that rests on nothing it did.
    pub fn alone(p: &Proto<L>) -> Unit<L> {
        let mut unit = Unit { all: Vec::new(), known: FastMap::default(), values: FastMap::default(), held: Vec::new(), epoch: 0, view: Default::default() };
        unit.add(p, None, 0);
        unit
    }

    /// `only`: the closure of `p` the code is for, when there is no other.
    pub fn new(lang: &mut L, p: &Proto<L>, keep: Option<Rc<Proto<L>>>, only: Option<&Closure<L>>) -> Unit<L> {
        let epoch = lang.jit_call_epoch();
        // SAFETY: it lives as long as the language.
        let epoch = if epoch.is_null() { 0 } else { unsafe { *epoch } };
        let mut unit = Unit { all: Vec::new(), known: FastMap::default(), values: FastMap::default(), held: Vec::new(), epoch, view: lang.jit_view() };
        unit.add(p, keep, 0);
        if let Some(c) = only {
            unit.capture(0, c);
        }
        let (mut k, mut words) = (0, 0);
        while k < unit.all.len() && words < LOOKED {
            words += unit.all[k].code.len();
            unit.look(lang, k);
            k += 1;
        }
        unit
    }

    /// Free what only building needs and counts no references, on any thread.
    pub fn slim(&mut self) {
        for f in &mut self.all {
            let f = &mut **f;
            (f.code, f.tails, f.guards, f.hints) = (Box::default(), Box::default(), Box::default(), None);
            (f.children, f.functions, f.ics) = (Vec::new(), Vec::new(), IcCopies::default());
            let j = &mut f.jit;
            (j.samples, j.first, j.declined, j.callees) = (Box::default(), Box::default(), Box::default(), Vec::new());
        }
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
                self.values.insert(word, v);
            }
        }
    }

    /// Know the function that `word` is.
    fn hold(&mut self, word: u64) {
        let Some(fields) = L::JIT_FIELD.filter(|_| !self.values.contains_key(&word)) else { return };
        let mut v = Box::new(std::mem::MaybeUninit::<L::Value>::uninit());
        // SAFETY: the word is of a value the view keeps, and `unpack` writes the whole value.
        let v = unsafe {
            (fields.words.unpack)(word, v.as_mut_ptr().cast());
            Box::from_raw(Box::into_raw(v).cast::<L::Value>())
        };
        if matches!(L::callee(&v), Callee::Closure(_)) {
            self.values.insert(word, &*v);
            self.held.push(v);
        }
    }

    /// Whether something captured is the value of `word`, which stays what it is then.
    pub fn is_captured(&self, word: u64) -> bool {
        self.values.contains_key(&word)
    }

    /// The call at `pc` of `p`, function `k`, whose callee is the value of `word`.
    fn settle(&mut self, lang: &mut L, (k, p): (usize, &Proto<L>), pc: usize, last: usize, word: u64) {
        let Some(&v) = self.values.get(&word) else { return };
        // SAFETY: the function that captured it has it.
        let v = unsafe { &*v };
        let Callee::Closure(c) = L::callee(v) else { return };
        // SAFETY: as above.
        let c = unsafe { &*std::ptr::from_ref(c) };
        let seen = self.all[k].jit.callee_at(last).map(|f| f.keep().clone());
        let q = seen.filter(|q| Rc::ptr_eq(q, &c.proto) || Rc::ptr_eq(q, &c.proto.base())).unwrap_or_else(|| c.proto.clone());
        let inner = self.all[k].depth + 1;
        if !worth(q.code.len(), inner) {
            return;
        }
        let bound = Rc::new(lang.jit_bind(v, p, pc));
        let f = self.add(&q.clone(), Some(q), inner);
        // SAFETY: as in `find`.
        let at = self.known[&unsafe { (*f).at() }];
        match self.all[at].captured() {
            // It is for the closure looked at first.
            Some(first) if !std::iter::zip(&first.values, &c.upvals).all(|(a, b)| same(a, b)) => return,
            Some(_) => {}
            None if at == 0 => return,
            None => self.capture(at, c),
        }
        self.all[k].settled.push((pc as u32, Settled { word, f, bound }));
    }

    /// Add what function `k` of the unit refers to.
    fn look(&mut self, lang: &mut L, k: usize) {
        let f = &self.all[k];
        let (depth, inner) = (f.depth, f.depth + 1);
        if depth != 0 && (f.vararg || f.bind) {
            return;
        }
        // What runs in place in part mostly calls nothing on the way.
        let whole = depth == 0 || f.code.len() <= MAX_WORDS;
        let worth = |words: usize| whole && worth(words, inner);
        // SAFETY: the unit keeps it, or its caller does.
        let p = unsafe { &*f.proto };
        for (last, q) in p.jit.callees::<L>() {
            if worth(q.code.len()) {
                let q = self.add(&q.clone(), Some(q), inner);
                self.all[k].jit.callees.push((last, q));
            }
        }
        // The values that registers were read to hold.
        let mut held: Vec<(usize, u64)> = Vec::new();
        for (pc, i) in p.insns().take_while(|&(pc, _)| whole || pc < NEAR) {
            let of = |r: usize| held.iter().find(|h| h.0 == r).map(|h| h.1);
            let got = match i.op() {
                Some(Op::NewClosure) => {
                    let child = &p.protos[i.du()];
                    if L::CALL_FEEDBACK && !child.shell && child.code.len() <= NEAR && worth(child.code.len()) {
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
                Some(Op::Move) => of(i.b()),
                Some(Op::GetUpval) => self.all[k].captured().and_then(|c| *c.words.get(i.b())?),
                Some(Op::Call) => {
                    if let Some(word) = of(i.a()).filter(|_| whole) {
                        self.settle(lang, (k, p), pc, pc + i.len as usize - 1, word);
                    }
                    None
                }
                Some(Op::GetGlobal | Op::SetGlobal | Op::SetField) => lang.jit_look(&mut self.view, p, pc, &i, None),
                Some(Op::GetField) => lang.jit_look(&mut self.view, p, pc, &i, of(i.b())),
                _ => None,
            };
            if let (Some(word), Some(Op::GetGlobal | Op::GetField)) = (got, i.op()) {
                self.hold(word);
            }
            if !held.is_empty() {
                let written = translate::written::<L>(&i);
                held.retain(|&(r, _)| written.is_some_and(|w| !w.iter().any(|&(first, n)| (first..first.saturating_add(n)).contains(&r))));
            }
            if let Some(word) = got {
                held.push((i.a(), word));
            }
        }
    }
}
