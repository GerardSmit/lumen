//! What compiled code takes for given about boxes: that nothing of one changes ([`GcBox::watch`]),
//! which its next exclusive borrow ends, or single facts ([`GcBox::rely`]), which the end of every
//! exclusive borrow checks. The same for things that are no boxes, whose owners tell of changes
//! themselves ([`rely_at`]).
//!
//! [`GcBox::watch`]: super::GcBox::watch
//! [`GcBox::rely`]: super::GcBox::rely

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use lumen_common::fasthash::FastMap;

/// A word that reads 1 for as long as everything taken for given with it holds, and 0 from then on.
#[repr(C)]
pub struct Signal {
    on: AtomicU32,
    /// Those that end when this one does.
    others: Mutex<Vec<Weak<Signal>>>,
}

pub type Flag = Arc<Signal>;

impl Signal {
    pub const fn new() -> Signal {
        Signal { on: AtomicU32::new(1), others: Mutex::new(Vec::new()) }
    }

    pub fn flag() -> Flag {
        Arc::new(Signal::new())
    }

    #[inline(always)]
    pub fn holds(&self) -> bool {
        self.on.load(Relaxed) == 1
    }

    /// The address of the word.
    pub fn at(&self) -> *const u32 {
        self.on.as_ptr()
    }

    /// Have `other` end when this one does, at once if it did.
    pub fn carry(&self, other: &Flag) {
        {
            let mut others = self.others.lock().unwrap_or_else(|e| e.into_inner());
            if self.holds() {
                if others.len() == others.capacity() {
                    others.retain(|f| f.strong_count() != 0);
                }
                others.push(Arc::downgrade(other));
                return;
            }
        }
        other.end();
    }

    pub(crate) fn end(&self) {
        let others = {
            let mut others = self.others.lock().unwrap_or_else(|e| e.into_inner());
            self.on.store(0, Relaxed);
            std::mem::take(&mut *others)
        };
        others.iter().filter_map(Weak::upgrade).for_each(|f| f.end());
    }
}

/// Something about a box, in the terms of its payload ([`GcPayload::holds`](super::GcPayload::holds)).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fact {
    pub kind: u8,
    /// The part of the payload whose value it is about, or [`Fact::NO_PLACE`].
    pub place: u32,
    pub name: Box<str>,
    pub word: u64,
    /// Whether those who rely on it write the place without telling. No fact about the value there
    /// can be relied on then.
    pub open: bool,
}

impl Fact {
    pub const NO_PLACE: u32 = u32::MAX;
}

/// A fact and the flags of those who rely on it.
struct Relied {
    fact: Fact,
    flags: Vec<Weak<Signal>>,
}

impl Relied {
    /// Tell all who rely on it that it is over; whether there were any.
    fn end(&self) -> bool {
        let live = self.flags.iter().filter_map(Weak::upgrade);
        live.fold(false, |_, flag| {
            flag.end();
            true
        })
    }

    fn is_live(&self) -> bool {
        self.flags.iter().any(|f| f.upgrade().is_some_and(|f| f.holds()))
    }
}

/// Whether the payload of the box at an address holds a fact.
pub(super) type Holds = unsafe fn(usize, &Fact) -> bool;

#[derive(Default)]
struct Watch {
    /// The flag of [`start`].
    whole: Option<Flag>,
    /// How often the box changed while it had one.
    changes: u8,
    facts: Vec<Relied>,
    /// How often a fact about a place ended.
    ended: Vec<(u32, u8)>,
    /// How often a fact was checked.
    checks: u32,
    /// How often a value changed that no fact is about, since it was last looked whether the facts there are
    /// matter to anybody.
    others: u8,
    holds: Option<Holds>,
}

static WATCHES: LazyLock<Mutex<FastMap<usize, Watch>>> = LazyLock::new(Mutex::default);
/// What is no box: how often it changed while it was relied on, and who does.
static OTHERS: LazyLock<Mutex<FastMap<usize, (u8, Vec<Weak<Signal>>)>>> = LazyLock::new(Mutex::default);

/// The most boxes watched.
const MOST: usize = 1 << 16;
/// A box that changed this often is not watched as a whole again.
const TRIES: u8 = 2;
/// The same for what is no box.
const TRIES_OTHERS: u8 = 8;
/// A box whose facts were checked this often costs more than they bring.
const MOST_CHECKS: u32 = 1 << 20;

fn lock<T>(all: &'static LazyLock<Mutex<T>>) -> MutexGuard<'static, T> {
    all.lock().unwrap_or_else(|e| e.into_inner())
}

/// What is known of the box at `at`, which was not freed since if it is `on`.
fn of(all: &mut FastMap<usize, Watch>, at: usize, on: bool) -> Option<&mut Watch> {
    if all.len() >= MOST && !all.contains_key(&at) {
        all.retain(|_, w| w.whole.as_ref().is_some_and(|f| Arc::strong_count(f) > 1) || w.facts.iter().any(Relied::is_live));
        if all.len() >= MOST / 2 {
            return None;
        }
    }
    let w = all.entry(at).or_default();
    if !on {
        w.facts.drain(..).for_each(|r| _ = r.end());
    }
    Some(w)
}

impl Watch {
    /// Note that a fact about `place` ended.
    fn note(&mut self, place: u32) {
        match self.ended.iter_mut().find(|e| e.0 == place) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => self.ended.push((place, 1)),
        }
    }

    /// End the facts that `over` names.
    fn end(&mut self, mut over: impl FnMut(&Fact) -> bool) {
        let gone: Vec<Relied> = self.facts.extract_if(.., |r| over(&r.fact)).collect();
        for r in gone {
            if r.end() {
                self.note(r.fact.place);
            }
        }
    }
}

/// The flag of the box at `at`, which reads 1 until [`changed`]; `on`: it has one already.
pub(super) fn start(at: usize, on: bool, relied: bool) -> Option<Flag> {
    let mut all = lock(&WATCHES);
    let w = of(&mut all, at, relied)?;
    if !on {
        if w.changes >= TRIES {
            return None;
        }
        w.whole = Some(Signal::flag());
    }
    w.whole.clone()
}

/// Rely on `fact` of the box at `at`, which holds, with `flag`; `on`: others are relied on already.
pub(super) fn rely(at: usize, on: bool, fact: Fact, flag: &Flag, holds: Holds) -> bool {
    let mut all = lock(&WATCHES);
    let Some(w) = of(&mut all, at, on).filter(|w| w.checks < MOST_CHECKS) else { return false };
    w.holds = Some(holds);
    if fact.open {
        w.end(|f| f.place == fact.place && !f.open);
    } else if fact.place != Fact::NO_PLACE && w.facts.iter().any(|r| r.fact.place == fact.place && r.fact.open && r.is_live()) {
        return false;
    }
    let k = w.facts.iter().position(|r| r.fact == fact).unwrap_or_else(|| {
        w.facts.push(Relied { fact, flags: Vec::new() });
        w.facts.len() - 1
    });
    let flags = &mut w.facts[k].flags;
    if flags.last().is_none_or(|f| f.as_ptr() != Arc::as_ptr(flag)) {
        if flags.len() == flags.capacity() {
            flags.retain(|f| f.strong_count() != 0);
        }
        flags.push(Arc::downgrade(flag));
    }
    true
}

/// The box at `at` changed, only its value at `place` if that is given. Whether facts about it are
/// relied on still.
#[cold]
pub(super) fn changed(at: usize, place: Option<u32>) -> bool {
    let mut all = lock(&WATCHES);
    let Some(w) = all.get_mut(&at) else { return false };
    if let Some(flag) = w.whole.take() {
        flag.end();
        w.changes = w.changes.saturating_add(1);
    }
    let Some(holds) = w.holds else { return false };
    if place.is_some_and(|p| w.facts.iter().all(|r| r.fact.place != p)) {
        w.others = w.others.wrapping_add(1);
        if w.others != 0 {
            return !w.facts.is_empty();
        }
    }
    w.facts.retain(Relied::is_live);
    let mut checks = w.checks;
    w.end(|f| {
        if place.is_some_and(|p| p != f.place) {
            return false;
        }
        checks = checks.saturating_add(1);
        // SAFETY: the box is alive and free, and of the payload that `holds` is for.
        checks >= MOST_CHECKS || !unsafe { holds(at, f) }
    });
    w.checks = checks;
    !w.facts.is_empty()
}

/// How often a fact about `place` of the box at `at` ended.
pub(super) fn ended(at: usize, place: u32) -> u8 {
    let all = lock(&WATCHES);
    all.get(&at).and_then(|w| w.ended.iter().find(|e| e.0 == place)).map_or(0, |e| e.1)
}

/// End what is taken for given of the value at `place` of the box at `at`: code writes there without
/// telling.
pub fn end_at(at: usize, place: u32) {
    if let Some(w) = lock(&WATCHES).get_mut(&at) {
        w.end(|f| f.place == place && !f.open);
    }
}

/// End all that is taken for given of the box at `at`.
pub fn end_all(at: usize) {
    if let Some(w) = lock(&WATCHES).get_mut(&at) {
        w.end(|_| true);
    }
}

/// Have `flag` read 0 from the next [`changed_at`] of `at` on, an address that stands for something
/// whose owner tells of changes. `false` when it changed too often.
pub fn rely_at(at: usize, flag: &Flag) -> bool {
    let mut all = lock(&OTHERS);
    let (changes, flags) = all.entry(at).or_default();
    if *changes >= TRIES_OTHERS {
        return false;
    }
    if flags.last().is_none_or(|f| f.as_ptr() != Arc::as_ptr(flag)) {
        if flags.len() == flags.capacity() {
            flags.retain(|f| f.strong_count() != 0);
        }
        flags.push(Arc::downgrade(flag));
    }
    true
}

/// What `at` stands for is not what it was for [`rely_at`].
#[cold]
pub fn changed_at(at: usize) {
    let mut all = lock(&OTHERS);
    let Some((changes, flags)) = all.get_mut(&at) else { return };
    let mut any = false;
    for flag in flags.drain(..).filter_map(|f| f.upgrade()) {
        flag.end();
        any = true;
    }
    *changes = changes.saturating_add(u8::from(any));
}
