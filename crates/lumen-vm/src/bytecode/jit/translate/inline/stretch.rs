//! Stretches: runs of a function's own instructions evaluated on values, the way a callee's body
//! is (see the parent module). What an instruction computes stays a value until a way out of the
//! stretch, where the registers read later are written: the registers in between are never
//! stored, counted or released, and an object nothing outside sees is never made. What the values
//! do not cover is left to the interpreter: a failed guard goes back to the start of the stretch,
//! before it stored anything. The last compile of a function whose guards keep failing has the
//! generic code of the same instructions for that instead.
use crate::bytecode::{PLACE, PLACED};
use super::*;
use super::made::{Lent, On, ROOM_CLASS};
use super::resume::Point;
use crate::bytecode::jit::profile::{note_new_way, Home, ALL_WAYS};
use crate::bytecode::jit::{
    improve, leave_out, leave_out_on_words, leaving, lose, settled, unsteady, wider, RecordField, RecordFill, RecordKind, Sample,
    SequenceSpec, AGAIN_WORD,
};
use crate::bytecode::jit::translate::table::seen_elem_path;
use crate::bytecode::Insn;
use crate::exec::IcSlot;
use std::cell::RefCell;
use std::rc::Weak;
use std::sync::Arc;

/// Instructions of the longest stretch.
pub(super) const MAX_LEN: usize = 160;
/// Code words of callees evaluated in one stretch. Repeating their guards and
/// exits across stretches can make the IR much larger than the caller.
const MAX_CALLEE_WORDS: usize = 128;
/// Times the stretches of one function are planned again without an instruction that did not
/// qualify.
const MAX_TRIES: usize = 48;
/// Values a stretch keeps out of the registers, at least.
const MIN_GAIN: i32 = 2;
/// What it takes to compile a code word again, in instructions run through the generic code instead.
const WORD_COST: usize = 128;
/// Nanoseconds such an instruction takes.
const GENERIC: u64 = 3;
/// Nanoseconds a leaf call takes longer than what it does in place.
const LEAF: u64 = 20;

/// How often an instruction is evaluated with failing guards before it no longer is.
pub(super) const TRIES: usize = 3;

/// The elements of an unmade list that one is chosen from with the index in a register.
const MOST_CHOICES: usize = 6;

/// An object a stretch does not make.
pub(super) struct Record {
    pub(super) of: Arc<dyn RecordKind>,
    pub(super) fields: Vec<Iv>,
    /// The instruction of the stretch it is made under.
    pub(super) pc: usize,
}

impl Record {
    pub(super) fn tag(&self) -> u8 {
        self.of.tag()
    }
}

/// A function a stretch does not make.
pub(super) struct MadeFn {
    /// The prototype whose `NewClosure` makes it, and of which of its functions.
    pub(super) q: *const u8,
    pub(super) child: usize,
    /// That function, if the unit has it.
    pub(super) f: Option<*const u8>,
    /// `Body::func` and `Body::words` of the body that makes it.
    pub(super) maker: Option<Iv>,
    pub(super) words: Option<Bound>,
    pub(super) upvals: Vec<Iv>,
    /// The instruction of the stretch it is made under.
    pub(super) pc: usize,
}

/// An instruction of the function compiled or of one run in place.
#[derive(Clone, Default)]
struct Spot {
    home: Arc<Home>,
    /// `Frozen::name`.
    name: Arc<str>,
    pc: u32,
    /// [`Frozen::worn`].
    level: u8,
}

/// What evaluation is to know of the instruction it is at.
#[derive(Default)]
struct Now {
    spot: Spot,
    loose: bool,
    /// Whether another try with one more failure evaluates the instruction in another way.
    another_way: Rc<Cell<bool>>,
    /// Where its failed guards go, by the point they go back to.
    bails: Vec<(Option<usize>, Block)>,
}

impl Now {
    fn of<L: Lang>(q: &Frozen<L>, loose: bool) -> Now {
        let spot = Spot { home: q.home.clone(), name: q.name.clone(), pc: 0, level: 0 };
        Now { spot, loose, ..Now::default() }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Reason {
    Guard,
    Declined,
    Poll,
}

/// What a failed guard is put down to: the fields of a [`Miss`] by those names.
struct Cause {
    spot: Spot,
    another_way: Rc<Cell<bool>>,
    way: Option<(*const Cell<Sample>, bool)>,
    reason: Reason,
}

/// The failed guards of one instruction of a stretch.
#[repr(C)]
pub(super) struct Miss {
    count: Cell<u32>,
    /// Failures after which their cost is looked at.
    most: u32,
    spot: Spot,
    /// The nanoseconds failures before those cost.
    lost: Cell<u64>,
    /// The guard is of a way a branch never went: the branch's sample, which the code keeps, and
    /// whether the way is its jump.
    way: Option<(*const Cell<Sample>, bool)>,
    reason: Reason,
    /// Final choice after all guards of this instruction were planned.
    another_way: bool,
    code: Rc<Misses>,
}

/// The guards of all the stretches of one compile, and what else its code tells of itself.
#[derive(Default)]
pub(in crate::bytecode::jit) struct Misses {
    /// The prototype, which its code is the code of.
    pub(in crate::bytecode::jit) of: Cell<usize>,
    /// The code is entered on words.
    pub(in crate::bytecode::jit) on_words: Cell<bool>,
    pub(in crate::bytecode::jit) given: Cell<crate::bytecode::jit::PerCount>,
    /// The code was entered at its start, when it was made for that to be known ([`Hints::first`]).
    ///
    /// [`Hints::first`]: crate::bytecode::jit::translate::Hints::first
    pub(in crate::bytecode::jit) started: Cell<u32>,
    /// The code words the quickly compiled code runs until it is worth optimizing, and whether it did.
    pub(in crate::bytecode::jit) work: Cell<i64>,
    pub(in crate::bytecode::jit) spent: Cell<u32>,
    /// Quick code whose IR did not fit in the speculative budget. If it
    /// runs enough, it must be translated anew.
    pub(in crate::bytecode::jit) rebuild: Cell<bool>,
    /// This body has already waited for calls on words to take over.
    pub(in crate::bytecode::jit) deferred: Cell<bool>,
    sites: RefCell<Vec<Weak<Miss>>>,
    /// The code was asked to be compiled again.
    told: Cell<bool>,
}

/// What evaluation of the function's stretches keeps between instructions.
pub(in crate::bytecode::jit::translate) struct Stretching {
    pub(super) suspended: Option<Rc<suspended::Loop>>,
    /// An instruction of the function is evaluated.
    pub(in crate::bytecode::jit::translate) on: bool,
    pub(super) records: Vec<Record>,
    now: Now,
    /// The instruction each cell that was not made is made under.
    pub(super) cells: Vec<usize>,
    pub(super) fns: Vec<MadeFn>,
    pub(super) choices: Vec<super::sorts::Choice>,
    pub(super) points: Vec<Point>,
    /// `analyze::live_before` of the prototypes run in place.
    pub(super) lives: Vec<(*const u8, (Vec<analyze::RegSet>, Vec<analyze::RegSet>))>,
    /// Instructions no stretch evaluates, and those that can only start one.
    shut: Vec<usize>,
    starts: Vec<usize>,
    tries: usize,
    /// Whether a stretch evaluated an instruction: its generic code starts none.
    evaluated: Vec<bool>,
    /// The instructions within the stretch that are not evaluated: ways through it end there.
    pub(super) holes: Vec<usize>,
    /// Whether an instruction stops a stretch, once known.
    stops: Vec<Option<bool>>,
    preds: Option<Rc<Vec<Vec<u32>>>>,
    /// The pc evaluated last.
    pub(super) step: usize,
    /// The first pc that did not evaluate, and whether for the ways that meet there.
    stuck: Option<(usize, bool)>,
    /// The blocks failed guards go to, the point they go back to and what they are put down to.
    blamed: Vec<(Block, Option<usize>, Cause)>,
    misses: Rc<Misses>,
    /// What [`Tr::word_of`] knows of the tags.
    tops: Option<i64>,
    /// `Miss::most` of the stretch evaluated.
    most: u32,
    /// The loops around the instruction evaluated that the stretch evaluates.
    pub(super) turning: usize,
    /// A turn of the innermost of them gives back the references it took.
    pub(super) giving: bool,
    /// An instruction could not take one as it does not.
    pub(super) wants: bool,
    /// How many of `State::owed`, the first, the loops around the instruction evaluated keep.
    pub(super) floor: usize,
    /// The part of a body evaluated next is a turn of a loop that goes on turn by turn, and whether one
    /// could not: what is known does not decide if there is another.
    pub(super) deciding: bool,
    pub(super) undecided: bool,
    /// Such loops, by their body and first pc.
    pub(super) open: Vec<(*const u8, usize)>,
    /// The words of callees evaluated in place, at most.
    pub(in crate::bytecode::jit::translate) room: usize,
}

/// See [`Stretching::enter`].
pub(super) struct Around(Now);

/// See [`Stretching::kept`].
pub(super) struct Kept {
    records: usize,
    cells: usize,
    fns: usize,
    choices: usize,
    points: usize,
    blamed: usize,
    bails: Vec<(Option<usize>, Block)>,
}

impl Stretching {
    pub(in crate::bytecode::jit::translate) fn new<L: Lang>(p: &Frozen<L>) -> Stretching {
        Stretching {
            suspended: None,
            on: false,
            records: Vec::new(),
            now: Now::of(p, false),
            cells: Vec::new(),
            fns: Vec::new(),
            choices: Vec::new(),
            points: Vec::new(),
            lives: Vec::new(),
            shut: Vec::new(),
            starts: Vec::new(),
            tries: 0,
            evaluated: Vec::new(),
            holes: Vec::new(),
            stops: Vec::new(),
            preds: None,
            step: 0,
            stuck: None,
            blamed: Vec::new(),
            misses: Rc::default(),
            tops: None,
            most: 0,
            turning: 0,
            giving: false,
            wants: false,
            floor: 0,
            deciding: false,
            undecided: false,
            open: Vec::new(),
            room: MAX_CALLEE_WORDS,
        }
    }

    /// Whether the references an instruction takes are given back before it runs again.
    pub(super) fn gives_back(&self) -> bool {
        self.turning == 0 || self.giving
    }

    /// Whether instruction `k` was evaluated, its own code left to failed guards.
    pub(in crate::bytecode::jit::translate) fn behind(&self, k: usize) -> bool {
        self.evaluated.get(k) == Some(&true)
    }

    pub(in crate::bytecode::jit::translate) fn misses(&self) -> Rc<Misses> {
        self.misses.clone()
    }

    pub(super) fn stuck(&self) -> bool {
        self.stuck.is_some()
    }

    /// The instruction at `pc`, worn to `level`, of the function evaluated is next.
    pub(super) fn begin(&mut self, pc: usize, level: usize) {
        let now = &mut self.now;
        (now.spot.pc, now.spot.level) = (pc as u32, level as u8);
        // Only a pending cause needs the previous instruction's choice.
        Rc::make_mut(&mut now.another_way).set(false);
        now.bails.clear();
    }

    /// `q` is evaluated in place for the instruction evaluated: what [`Stretching::leave`] is to be given
    /// behind it.
    pub(super) fn enter<L: Lang>(&mut self, q: &Frozen<L>) -> Around {
        let loose = self.now.loose;
        Around(std::mem::replace(&mut self.now, Now::of(q, loose)))
    }

    pub(super) fn leave(&mut self, around: Around) {
        self.now = around.0;
    }

    /// Whether the instruction evaluated is no longer to be.
    pub(super) fn is_worn(&self) -> bool {
        self.now.spot.level as usize >= TRIES
    }

    fn choice(&self, made: bool) -> bool {
        if !made {
            self.now.another_way.set(true);
        }
        made
    }

    /// Whether the instruction evaluated assumes nothing that feedback only suggests.
    pub(super) fn wide(&self) -> bool {
        self.choice(self.now.spot.level != 0)
    }

    /// Whether it does not assume the kinds of the objects it saw either.
    pub(super) fn wider(&self) -> bool {
        self.choice(self.now.spot.level > 1)
    }

    /// Whether values read before it may be nil where numbers are usual.
    pub(super) fn loose(&self) -> bool {
        self.choice(self.now.loose || self.now.spot.level != 0)
    }

    /// They may from here on.
    pub(super) fn loosen(&mut self) {
        self.now.loose = true;
    }

    /// An unmade object like `r` of `fields`.
    pub(super) fn like(&mut self, r: usize, fields: Vec<Iv>) -> Iv {
        self.instead(r, self.records[r].of.clone(), fields)
    }

    /// Whether the unmade objects `x` and `y` have the same fields.
    pub(super) fn one_kind(&self, x: usize, y: usize) -> bool {
        let (x, y) = (&self.records[x], &self.records[y]);
        x.fields.len() == y.fields.len() && x.of.alike(&*y.of)
    }

    /// What the unmade object `r` is once it is one of `of`, of `fields`.
    pub(super) fn instead(&mut self, r: usize, of: Arc<dyn RecordKind>, fields: Vec<Iv>) -> Iv {
        let now = Record { of, fields, pc: self.records[r].pc };
        self.records.push(now);
        Iv::Rec(self.records.len() - 1)
    }

    /// What a loop over `v` goes over, and from where, when `v` is an iterator that was not made.
    pub(super) fn unmade_loop(&self, v: Iv) -> Option<(Iv, f64)> {
        let Iv::Rec(r) = v else { return None };
        let of = &self.records[r];
        Some((*of.fields.first()?, of.of.loops()?))
    }

    /// What a guard of the instruction evaluated that fails is put down to.
    fn cause(&self, way: Option<(*const Cell<Sample>, bool)>, reason: Reason) -> Cause {
        Cause { spot: self.now.spot.clone(), another_way: self.now.another_way.clone(), way, reason }
    }

    /// How much there is of what evaluation adds to, for [`Stretching::back_to`].
    pub(super) fn kept(&self) -> Kept {
        Kept {
            records: self.records.len(),
            cells: self.cells.len(),
            fns: self.fns.len(),
            choices: self.choices.len(),
            points: self.points.len(),
            blamed: self.blamed.len(),
            bails: self.now.bails.clone(),
        }
    }

    /// Forget what was evaluated since `kept`.
    pub(super) fn back_to(&mut self, kept: Kept) {
        self.records.truncate(kept.records);
        self.cells.truncate(kept.cells);
        self.fns.truncate(kept.fns);
        self.choices.truncate(kept.choices);
        self.points.truncate(kept.points);
        self.blamed.truncate(kept.blamed);
        self.now.bails = kept.bails;
    }

    /// What did not evaluate was tried in vain only.
    pub(super) fn unstick(&mut self) {
        self.stuck = None;
    }

    /// The instruction at `pc` does not evaluate.
    pub(super) fn fail(&mut self, pc: usize) {
        self.stuck.get_or_insert((pc, false));
    }

    /// The instruction that the unmade `v` is made under.
    fn made_at(&self, v: Iv) -> usize {
        match v {
            Iv::Rec(r) => self.records[r].pc,
            Iv::Cell(c) => self.cells[c],
            Iv::Fn(f) => self.fns[f].pc,
            _ => self.step,
        }
    }

    /// The ways into the instruction at `pc` do not meet.
    pub(super) fn unjoined(&mut self, pc: usize) {
        self.stuck.get_or_insert((pc, true));
    }
}

impl Miss {
    pub(super) fn taken<L: Lang>(&self, th: &mut crate::bytecode::Thread<L>) {
        if let Some(counts) = &mut th.jit.exits {
            let what = match self.reason {
                Reason::Guard => "guard",
                Reason::Declined => "declined",
                Reason::Poll => "poll",
            };
            counts.note(&self.spot.home, || self.spot.name.clone(), self.spot.pc, what);
        }
    }

    /// What all the failures cost, in code of a function of `words` words.
    fn loss(&self, words: usize) -> u64 {
        self.lost.get() + self.count.get() as u64 * Self::cost(words) / self.most.max(1) as u64
    }

    /// What `Miss::most` failures cost that go on in generic code.
    fn cost(words: usize) -> u64 {
        (words * WORD_COST) as u64 * GENERIC
    }

    /// The guard failed after effects, at `pc` of the function whose frame is innermost: when that costs too
    /// much, compile it again with the instruction left out of its stretch.
    pub(super) fn left<L: Lang>(&self, lang: &mut L, th: &mut crate::bytecode::Thread<L>, pc: usize) {
        // SAFETY: the code that runs keeps its prototype.
        let p = unsafe { &*(self.code.of.get() as *const Proto<L>) };
        if self.is_poll() {
            crate::bytecode::jit::polled(lang, th, p, pc);
            return;
        }
        if self.costs(p, leaving(p), None) {
            leave_out(lang, th, p, &self.code);
        }
    }

    /// Whether the guard only polls.
    pub(super) fn is_poll(&self) -> bool {
        self.reason == Reason::Poll
    }

    /// [`Miss::left`] in the code of the function `func` that is entered on words, whose rest took the
    /// interpreter `ns` nanoseconds.
    pub(super) fn left_on_words<L: Lang>(&self, lang: &mut L, func: &L::Value, ns: u64) {
        if self.is_poll() {
            return;
        }
        let Callee::Closure(c) = L::callee(func) else { return };
        let p = &c.proto;
        // What is left may be long in any code, so that no single failure tells much.
        let most = p.code.len() as u64 * AGAIN_WORD / LEAST_LEFT;
        if self.costs(p, ns.clamp(leaving(p), most.max(leaving(p))), Some(self.code.given.get())) {
            leave_out_on_words(lang, c, func, &self.code);
        }
    }

    /// A failure of the guard cost `ns` nanoseconds: whether to compile `p` again for it.
    fn costs<L: Lang>(&self, p: &Proto<L>, ns: u64, on_words: Option<crate::bytecode::jit::PerCount>) -> bool {
        self.lost.set(self.lost.get() + ns);
        !self.code.told.get() && (lose(p, ns, self.times()) || unsteady(p, on_words))
    }

    /// How often code was compiled again for this. (A way that a branch went is known from then on.)
    fn times(&self) -> u32 {
        if self.way.is_some() { 0 } else { self.spot.level.into() }
    }
}

impl Misses {
    fn site(self: &Rc<Self>, cause: Cause, most: u32) -> Rc<Miss> {
        let Cause { spot, another_way, way, reason } = cause;
        // leave_blamed runs after evaluation. All guards now see the same
        // final choice, so the shared planning cell can go with the causes.
        let miss = Rc::new(Miss {
            count: Cell::new(0), most, spot, lost: Cell::new(0), way, reason,
            another_way: another_way.get(), code: self.clone(),
        });
        if !miss.is_poll() {
            self.sites.borrow_mut().push(Rc::downgrade(&miss));
        }
        miss
    }

    /// When guard failures already paid for a rebuild, include every observed
    /// miss in that replacement. Otherwise each rare miss can trigger a separate
    /// rebuild of the same caller. For an unrelated rebuild keep the normal
    /// per-site cost threshold. Never widen a site that has not failed.
    fn failing(&self, words: usize, asked: bool) -> impl Iterator<Item = Rc<Miss>> {
        let least = if asked { 1 } else { (words as u64 * AGAIN_WORD / SHARE).max(1) };
        let sites: Vec<_> = self.sites.borrow().iter().filter_map(Weak::upgrade)
            .filter(|m| m.loss(words) >= least).collect();
        sites.into_iter()
    }

    /// Whether those are all of ways that branches never went.
    pub(in crate::bytecode::jit) fn new_ways(&self, words: usize) -> bool {
        let mut failing = self.failing(words, true).peekable();
        failing.peek().is_some() && failing.all(|m| m.way.is_some() || m.spot.pc == ALL_WAYS)
    }

    /// Have the instructions of the guards that fail assume less, if they are to blame (`wears`); the first
    /// time only, as the next compile does. A branch that went a new way has that told of it instead.
    /// Those instructions, for the log.
    pub(in crate::bytecode::jit) fn learn(&self, words: usize, asked: bool, wears: bool) -> String {
        let mut all = String::new();
        if self.told.replace(true) {
            return all;
        }
        for m in self.failing(words, asked) {
            let Spot { home, name, pc, level } = &m.spot;
            match m.way {
                // SAFETY: the prototype of the branch is there.
                Some((sample, jumped)) if home.lives() => note_new_way(unsafe { &*sample }, jumped),
                Some(_) => {}
                None if *pc == ALL_WAYS => home.wear(*pc, 1),
                None if wears => home.wear(*pc, if m.another_way { level + 1 } else { TRIES as u8 }),
                None => {}
            }
            if !name.is_empty() {
                let at = if *pc == ALL_WAYS { "unusual ways".into() } else { pc.to_string() };
                all += &format!("{}{name}@{at}", if all.is_empty() { "" } else { ", " });
            }
        }
        all
    }
}

#[test]
fn repeated_handoffs_wear_the_instruction_but_polls_do_not() {
    let code = Rc::new(Misses::default());
    let home = Arc::new(Home::default());
    let site = |pc, reason| code.site(Cause {
        spot: Spot { home: home.clone(), pc, ..Spot::default() },
        another_way: Rc::default(),
        way: None,
        reason,
    }, 8);
    let declined = site(11, Reason::Declined);
    let poll = site(12, Reason::Poll);
    for m in [&declined, &poll] {
        m.lost.set(20 * AGAIN_WORD);
    }
    assert!(Rc::ptr_eq(&declined.code, &code));
    assert!(poll.is_poll());
    assert!(Rc::ptr_eq(&poll.code, &code));
    assert_eq!(code.sites.borrow().len(), 1);
    code.learn(20, true, true);
    assert_eq!(&*home.worn(), &[(11, TRIES as u8)]);
}

#[test]
fn a_paid_rebuild_accounts_for_small_misses_but_not_untaken_guards() {
    let code = Rc::new(Misses::default());
    let home = Arc::new(Home::default());
    let misses = [3, 5, 9].map(|pc| code.site(Cause {
        spot: Spot { home: home.clone(), pc, ..Spot::default() },
        another_way: Rc::new(Cell::new(true)),
        way: None,
        reason: Reason::Guard,
    }, 8));
    misses[0].lost.set(100 * AGAIN_WORD);
    misses[1].lost.set(1);
    assert_eq!(code.failing(100, false).count(), 1);
    code.learn(100, true, true);
    assert_eq!(&*home.worn(), &[(3, 1), (5, 1)]);
}

#[test]
fn guards_keep_the_final_choice_without_the_planning_cell() {
    let code = Rc::new(Misses::default());
    let home = Arc::new(Home::default());
    let choice = Rc::new(Cell::new(false));
    let cause = |pc| Cause {
        spot: Spot { home: home.clone(), pc, ..Spot::default() },
        another_way: choice.clone(),
        way: None,
        reason: Reason::Guard,
    };
    let first = cause(7);
    // The guard was planned before the evaluator found an alternative.
    choice.set(true);
    let miss = code.site(first, 8);
    choice.set(false);
    let unused = code.site(cause(8), 8);
    assert_eq!(Rc::strong_count(&choice), 1);
    assert!(miss.another_way && !unused.another_way);
    assert_eq!(code.failing(20, true).count(), 0);
    miss.lost.set(1);
    code.learn(20, true, true);
    assert_eq!(&*home.worn(), &[(7, 1)]);
}

/// Failures of code entered on words it takes at least to compile it again.
const LEAST_LEFT: u64 = 32;

/// The part of what a compile takes that the failures of one guard cost at least to count for it.
const SHARE: u64 = 16;

/// The guards of `miss` failed `Miss::most` times more: when that costs too much, compile the function
/// again with the instruction left out of its stretch. Nonzero once other code is there to go on in.
// SAFETY: native code passes its live frame and a `Miss` its payload owns.
unsafe extern "C" fn unfit<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, miss: *const Miss) -> u32 {
    let miss = &*miss;
    miss.count.set(0);
    let p = &*(miss.code.of.get() as *const Proto<L>);
    if miss.is_poll() || miss.code.told.get() {
        return u32::from(settled(p));
    }
    miss.lost.set(miss.lost.get() + Miss::cost(p.code.len()));
    if lose(p, Miss::cost(p.code.len()), miss.times()) || unsteady(p, None) {
        let (lang, th) = helpers::parts(frame);
        leave_out(lang, th, p, &miss.code);
    }
    0
}

/// See [`Other::learned`].
#[derive(Clone, Copy, PartialEq)]
enum Learned {
    Nothing,
    /// Containers that only the first ones of a kind were taken to be like
    /// ([`IcSlot::is_early`](crate::exec::IcSlot::is_early)).
    Early,
    More,
}

/// An access that native code makes in place for the containers it had seen.
pub(super) struct Other {
    /// Calls of the leaf left until another container is looked for, of `most`; none when 0.
    left: Cell<u32>,
    most: u32,
    /// The prototype, which the code keeps, and the last word of the access.
    q: *const u8,
    last: usize,
    /// For an element, whether it stores, and how. The leaf of a field puts what it finds in the
    /// cache of the site.
    elem: Option<(bool, ElemPath)>,
    /// The cells of a field's cache.
    cells: *const u8,
    /// What they have by now that the code is not made for.
    learned: Option<Box<dyn Fn() -> Learned>>,
    /// The instruction.
    spot: Spot,
    code: Rc<Misses>,
}

/// Leaf calls per code word of the function that are worth a compile.
const LEAVES: usize = 64;

/// The access of `site` took its leaf often, now for `obj`: when that is a container it had not
/// seen, compile the function again, for both.
// SAFETY: native code passes its live frame, an `Other` its payload owns and a live value.
#[inline]
unsafe fn count_other<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: &Other, obj: *const u8) {
    match site.left.get() {
        0 => {}
        1 => another(frame, site, obj.cast()),
        n => site.left.set(n - 1),
    }
}

/// [`Lang::JIT_LEAF_FIELD`], counted.
// SAFETY: as for `count_other`.
pub(super) unsafe extern "C" fn other_field<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: *const Other, obj: *const u8) -> u64 {
    let site = &*site;
    count_other(frame, site, obj);
    let leaf = L::JIT_LEAF_FIELD.unwrap_unchecked();
    leaf((*(*frame).interp).lang.cast(), obj, site.q, site.last as u32, site.cells)
}

/// [`Lang::JIT_LEAF_FIELD`] of the value of `w`, which something else keeps.
// SAFETY: native code passes the language, an `Other` its payload owns and a word.
pub(super) unsafe extern "C" fn field_of_word<L: Lang>(lang: *mut L, site: *const Other, w: u64) -> u64 {
    let site = &*site;
    let v = std::mem::ManuallyDrop::new(crate::bytecode::jit::words::value::<L>(w));
    let leaf = L::JIT_LEAF_FIELD.unwrap_unchecked();
    leaf(lang.cast(), std::ptr::from_ref(&*v).cast(), site.q, site.last as u32, site.cells)
}

/// `FieldSet::put` of [`Lang::JIT_FIELD`], counted.
// SAFETY: as for `count_other`, with words for the values.
pub(super) unsafe extern "C" fn other_put<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: *const Other, on: u64, word: u64, name: u64) -> u64 {
    let site = &*site;
    count_other(frame, site, std::ptr::null());
    let set = L::JIT_FIELD.unwrap_unchecked().set.unwrap_unchecked();
    (set.put)((*(*frame).interp).lang.cast(), on, word, name, site.cells)
}

/// `ElemLeaf::get` of [`Lang::JIT_LEAF_ELEM`], counted.
// SAFETY: as for `count_other`.
pub(super) unsafe extern "C" fn other_elem<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: *const Other, obj: *const u8, n: f64, kind: u32) -> u64 {
    count_other(frame, &*site, obj);
    (L::JIT_LEAF_ELEM.unwrap_unchecked().get)((*(*frame).interp).lang.cast(), obj, n, kind)
}

/// `ElemLeaf::plain` of [`Lang::JIT_LEAF_ELEM`], counted.
// SAFETY: as for `count_other`.
pub(super) unsafe extern "C" fn other_plain<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: *const Other, obj: *const u8, n: f64) -> u64 {
    count_other(frame, &*site, obj);
    (L::JIT_LEAF_ELEM.unwrap_unchecked().plain)((*(*frame).interp).lang.cast(), obj, n)
}

/// `ElemLeaf::at` of [`Lang::JIT_LEAF_ELEM`], counted.
// SAFETY: as for `count_other`.
pub(super) unsafe extern "C" fn other_elem_at<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: *const Other, obj: *const u8, n: f64, kind: u32) -> *mut u8 {
    count_other(frame, &*site, obj);
    (L::JIT_LEAF_ELEM.unwrap_unchecked().at)((*(*frame).interp).lang.cast(), obj, n, kind)
}

#[cold]
unsafe fn another<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, site: &Other, obj: *const L::Value) {
    site.left.set(site.most);
    let c = &*(*frame).interp;
    let q = &*(site.q as *const Proto<L>);
    if let Some((set, path)) = site.elem {
        q.jit.note_elem(site.last, (*c.lang).jit_elem_class(&*obj));
        if path.covers(seen_elem_path::<L>(&q.jit, site.last, set, false)) {
            return;
        }
    }
    let learned = site.learned.as_ref().map_or(Learned::More, |learned| learned());
    if learned == Learned::Nothing || site.code.told.get() {
        return;
    }
    let p = &*(site.code.of.get() as *const Proto<L>);
    if lose(p, u64::from(site.most) * LEAF, p.jit.widened.get()) && settled(p) && wider(p) {
        site.code.told.set(true);
        if learned == Learned::Early {
            // There are more of them.
            site.spot.home.wear(site.spot.pc, 1);
        }
        if site.code.on_words.get() {
            if crate::bytecode::jit::log_enabled() {
                let at = (q.label(), site.last, site.elem.is_some());
                crate::bytecode::jit::log(format_args!("{} on words: another container at {} of {}, element {}", p.label(), at.1, at.0, at.2));
            }
            crate::bytecode::jit::words::again(&mut *c.lang, frame);
        } else {
            let (lang, th) = helpers::parts(frame);
            improve(lang, th, p, "another container");
        }
    }
}

/// What a register gets at the end of a stretch.
pub(super) enum Out {
    Num(V),
    Int(V),
    Bool(V),
    /// The slot's tag word and payload word, and the handle to count, on a condition if one is given.
    Slot { word: V, payload: Option<V>, held: Option<(Option<V>, V)> },
}

impl<L: Lang> Tr<'_, '_, L> {
    /// What counts the leaf calls of the element access at `at` of `q`, compiled for `path`.
    pub(super) fn elem_misses(&mut self, q: &Frozen<L>, at: usize, i: &Insn, path: ElemPath) -> V {
        let elem = Some((i.op() == Some(Op::SetIndex), path));
        self.other_site(q.at().cast(), at + i.len as usize - 1, elem, (std::ptr::null(), None), false)
    }

    /// The same of the field read at `at` of `q` with the cache `cells`, whose ways are `full`.
    pub(super) fn field_misses(&mut self, q: *const u8, at: usize, cells: *const Cell<L::Ic>, full: bool) -> V {
        type Sites<L> = crate::exec::IcSites<<L as Lang>::Ic, { crate::bytecode::IC_WAYS }>;
        // SAFETY: `cells` is of a function of the unit.
        let (live, known) = unsafe {
            let live = crate::exec::IcCopies::<L::Ic, { crate::bytecode::IC_WAYS }>::original(cells, 0);
            (live, Sites::<L>::states(&*cells).collect::<Vec<_>>())
        };
        // SAFETY: the code keeps the prototype, whose cells do not move.
        let learned = move || unsafe { Sites::<L>::states(&*live) }.fold(Learned::Nothing, |all, now| {
            if known.iter().any(|then| then.covers(&now)) {
                all
            } else if all != Learned::More && known.iter().any(|then| now.is_early(then)) {
                Learned::Early
            } else {
                Learned::More
            }
        });
        self.other_site(q, at, None, (live.cast(), Some(Box::new(learned))), full)
    }

    fn other_site(
        &mut self, q: *const u8, last: usize, elem: Option<(bool, ElemPath)>, (cells, learned): (*const u8, Option<Box<dyn Fn() -> Learned>>), full: bool,
    ) -> V {
        let most = if full { 0 } else { (self.p.code.len() * LEAVES) as u32 };
        let (spot, code) = (self.stretch.now.spot.clone(), self.stretch.misses.clone());
        let site = Rc::new(Other { left: Cell::new(most), most, q, last, elem, cells, learned, spot, code });
        let to = self.ptrc(Rc::as_ptr(&site) as i64);
        self.pins.push(site);
        to
    }

    /// The encoding words of a stretch are in.
    pub(super) fn words() -> Option<PackFns> {
        L::JIT_FIELD.map(|f| f.words).filter(|w| w.layout.word_size == 8)
    }

    /// Evaluate a stretch that starts at instruction `k`, if one is worth it. The builder is then
    /// where a failed guard goes on, with the generic code of the instructions to follow.
    pub(in crate::bytecode::jit::translate) fn stretch(&mut self, k: usize) {
        let fits = L::CALL_FEEDBACK && L::JIT_FACTS && !self.aot && self.outer.is_none() && self.borrowed == 0;
        let plain = self.spec.rc.is_some() && self.spec.int_tag.is_none() && Self::words().is_some();
        if !fits || !plain || self.stretch.behind(k) || cfg!(target_family = "wasm") {
            return;
        }
        if let Some(plan) = self.private_loop(k) {
            self.stretch.holes.clear();
            let end = plan.end;
            self.stretch.suspended = Some(plan);
            let done = self.evaluate(k, end);
            self.stretch.suspended = None;
            if done {
                self.stretch.evaluated.resize(self.an.insns.len(), false);
                self.stretch.evaluated[k..end].fill(true);
                return;
            }
        }
        while let Some(end) = self.stretch_end(k) {
            if self.stretch.tries >= MAX_TRIES {
                return;
            }
            if self.evaluate(k, end) {
                self.stretch.evaluated.resize(self.an.insns.len(), false);
                for k in (k..end).filter(|k| !self.stretch.holes.contains(k)) {
                    self.stretch.evaluated[k] = true;
                }
                return;
            }
            self.stretch.tries += 1;
        }
    }

    /// Evaluate the instructions `first..end`. Otherwise the instruction that did not evaluate is
    /// left out of later stretches, and no code is made.
    fn evaluate(&mut self, first: usize, end: usize) -> bool {
        let pc = self.an.insns[first].0;
        let end_pc = self.an.insns.get(end).map_or(self.p.code.len(), |&(pc, _)| pc);
        let mark = self.fb.mark();
        let (run, generic, tell) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let miss = self.fb.append_block_param(tell, PTR);
        self.fb.jump(run, &[]);
        self.fb.switch_to_block(run);
        // Guards that failed before may again: the generic code is there for those.
        let again = (first..end).any(|k| !self.stretch.holes.contains(&k) && self.p.worn(self.an.insns[k].0) != 0);
        let leaves = self.left.is_some() && !again;
        let (lost, least) = if leaves { ((leaving(self.p.whole()) / GENERIC) as usize, 8) } else { (end - first, 256) };
        self.stretch.most = (self.p.code.len() * WORD_COST / lost).max(least) as u32;
        let words = Some(self.own_words());
        let body = Body {
            q: self.p,
            recv: None,
            args: Vec::new(),
            upvals: None,
            only: self.only,
            made: None,
            func: None,
            words,
            bail: Cell::new(generic),
            depth: 0,
            own: Some((pc, end_pc)),
            whole: false,
            site: None,
            ways: None,
        };
        let (facts, clean) = (self.facts.clone(), self.clean);
        self.stretch.on = true;
        if let Some(plan) = self.stretch.suspended.clone() {
            if self.inline_suspension(&body, &plan, State::new(self.n()), &mut { self.stretch.room }).is_none() {
                self.stretch.fail(pc);
            }
        } else {
            self.run(&body, State::new(self.n()), &mut { self.stretch.room });
        }
        self.stretch.on = false;
        self.stretch.now = Now::of(self.p, false);
        (self.facts, self.clean) = (facts, clean);
        let name = &self.p.name;
        if let Some((stuck, unjoined)) = self.stretch.stuck.take() {
            self.stretch.points.clear();
            self.stretch.blamed.clear();
            self.fb.abandon(mark);
            if self.stretch.suspended.is_some() {
                return false;
            }
            let at = self.an.index(stuck);
            let op = self.an.insns[at].1.op();
            crate::bytecode::jit::log_with(|| format!("{name}@{pc}: not evaluated past {stuck} ({op:?})"));
            let left_out = if unjoined && !self.stretch.starts.contains(&at) { &mut self.stretch.starts } else { &mut self.stretch.shut };
            // Where it is left out already, planning does not get there: nothing starts here.
            let at = if left_out.contains(&at) { first } else { at };
            left_out.push(at);
            return false;
        }
        crate::bytecode::jit::log_with(|| format!("{name}@{pc}: evaluated to {end_pc}"));
        self.leave_blamed(tell, generic);
        self.leave_points();
        if self.fb.is_reached(tell) {
            self.fb.switch_to_block(tell);
            self.fb.mark_cold();
            let f = self.helper(unfit::<L> as *const () as usize, &[PTR, PTR], Some(Type::I32));
            let left = self.fb.call_fn(f, &[self.frame, miss])[0];
            let out = self.fb.create_block();
            self.fb.brif(left, out, &[], generic, &[]);
            self.fb.switch_to_block(out);
            self.fb.mark_cold();
            self.exit(pc, crate::exec::tier::EXIT_RESUME);
        }
        if self.fb.is_reached(generic) {
            self.fb.switch_to_block(generic);
            self.fb.mark_cold();
            if let Some(left) = self.left.as_mut().filter(|_| leaves) {
                left.push(pc as u32);
                self.exit(pc, crate::exec::tier::EXIT_RESUME);
            }
        }
        true
    }

    /// Evaluate all of the function as `body`, whose ways that return `end` finishes.
    pub(super) fn evaluate_whole(&mut self, body: &Body<'_, L>, mut end: impl FnMut(&mut Self, Block, State) -> Option<()>) -> Result<(), String> {
        let lost = (leaving(self.p.whole()) / GENERIC) as usize;
        self.stretch.most = (self.p.code.len() * WORD_COST / lost.max(1)).max(8) as u32;
        self.stretch.on = true;
        let mut entry = State { fresh: true, ..State::new(self.n()) };
        self.enter_lists(body, &mut entry.env);
        for (b, s) in self.run(body, entry, &mut { self.stretch.room }) {
            if !self.stretch.stuck() && end(self, b, s).is_none() {
                self.stretch.fail(self.stretch.step);
            }
        }
        self.stretch.on = false;
        if let Some((at, unjoined)) = self.stretch.stuck {
            let op = self.p.insn(at).and_then(|i| i.op());
            return Err(if unjoined { format!("the ways to {at} do not meet") } else { format!("{op:?} at {at} does not evaluate") });
        }
        let none = self.fb.create_block();
        self.leave_blamed(none, none);
        if self.fb.is_reached(none) {
            return Err("a guard has no way on".into());
        }
        self.leave_points();
        Ok(())
    }

    /// The instructions each instruction is reached from.
    fn predecessors(&mut self) -> Rc<Vec<Vec<u32>>> {
        if let Some(p) = &self.stretch.preds {
            return p.clone();
        }
        let mut preds = vec![Vec::new(); self.an.insns.len()];
        for (k, &(pc, i)) in self.an.insns.iter().enumerate() {
            if !self.an.reachable[k] {
                continue;
            }
            for t in analyze::flow(self.p, pc, &i).0 {
                if let Some(&at) = self.an.at.get(t).filter(|&&at| at != u32::MAX) {
                    preds[at as usize].push(k as u32);
                }
            }
        }
        let preds = Rc::new(preds);
        self.stretch.preds = Some(preds.clone());
        preds
    }

    /// Where the stretch from instruction `first` ends (exclusive): the longest run whose instructions
    /// evaluate on the ways feedback saw taken, and that keeps more than next to nothing out of the
    /// registers. `None` when there is none. A way ends early at an instruction that does not
    /// evaluate or that is entered from elsewhere (`Stretching::holes`), as long as others go on.
    fn stretch_end(&mut self, first: usize) -> Option<usize> {
        let preds = self.predecessors();
        let count = self.an.insns.len();
        let mut reached = vec![false; MAX_LEN + 1];
        reached[0] = true;
        // Those that a way comes to that left the stretch.
        let mut outside = vec![false; MAX_LEN + 1];
        let (mut far, mut end, mut gain) = (first, first, 0i32);
        let mut written = analyze::RegSet::default();
        // The registers with a function made here: one read later is made after all.
        let mut fns: Vec<(usize, usize)> = Vec::new();
        self.stretch.holes.clear();
        let mut last = None;
        while end < count && end - first < MAX_LEN && end <= far {
            let k = end;
            if k != first && reached[k - first] && self.pays(k, &written, gain - self.kept_fns(k, &fns)) {
                last = Some(k);
            }
            let (pc, i) = self.an.insns[k];
            let makes = made_by(self.p, pc, &i, 0, Within::Points);
            let native = self.p.native_maker(pc, &i);
            let entered = || {
                let leader = self.an.leader[k];
                leader && (self.an.headers.iter().any(|h| h.pc == pc) || preds[k].iter().any(|&p| !(first..k).contains(&(p as usize))))
            };
            let away = k != first && (outside[k - first] || entered());
            if !away && !reached[k - first] {
                end += 1;
                continue;
            }
            if away || self.stops(k) || (k != first && self.stretch.starts.contains(&k)) {
                if k == first || far <= k {
                    break;
                }
                self.stretch.holes.push(k);
                end += 1;
                for t in analyze::flow(self.p, pc, &i).0 {
                    let at = self.an.at.get(t).map_or(usize::MAX, |&at| at as usize);
                    if at > k && at - first <= MAX_LEN {
                        outside[at - first] = true;
                    }
                }
                continue;
            }
            gain += match i.op() {
                Some(Op::Call | Op::NewClosure) => 6,
                Some(Op::GetField | Op::SetField) if self.p.jit.callee_at(pc + i.len as usize - 1).is_some() => 6,
                Some(Op::GetField) if self.p.jit.word_at(pc + i.len as usize - 1).is_some() => 4,
                Some(Op::NewCell) => 4,
                Some(Op::IterNext) => 3,
                Some(Op::GetField | Op::GetIndex | Op::GetUpvalCell | Op::GetCell | Op::GetGlobal | Op::Eq | Op::Ne) => 1,
                None if makes.is_some() || native.is_some() => 6,
                None if L::ext_raises(&i) => {
                    written = written.union(&self.an.defs[k]);
                    end += 1;
                    continue;
                }
                None if L::JIT_SEQUENCE.is_some_and(|s| (s.unpack)(&i).is_some() || (s.extend)(&i).is_some()) => 4,
                None if L::JIT_COPY.is_some_and(|c| (c.of)(&i).is_some()) => 4,
                None => 1,
                _ => 0,
            };
            fns.retain(|&(r, _)| !self.an.defs[k].contains(r));
            match i.op() {
                Some(Op::NewClosure) => fns.push((i.a(), k)),
                Some(Op::Move) => fns.extend(fns.iter().find(|f| f.0 == i.b()).map(|f| (i.a(), f.1))),
                _ => {}
            }
            written = written.union(&self.an.defs[k]);
            end += 1;
            if matches!(self.p.jit.native_at(pc).map(|site| site.what), Some(NativeUse::Each(op)) if op.lists()) {
                break;
            }
            let wide = self.p.worn(pc) != 0;
            let rare = self.p.rare_way(pc, i).filter(|&t| !wide && self.step_end(k) != Some(t));
            let past = makes.and_then(|m| m.next).or(native.map(|m| m.0.next));
            for t in analyze::flow(self.p, pc, &i).0.into_iter().filter(|&t| rare != Some(t) && past.is_none_or(|p| p == t)) {
                let Some(&at) = self.an.at.get(t).filter(|&&at| at != u32::MAX) else { continue };
                let at = at as usize;
                if at > k && at - first <= MAX_LEN {
                    reached[at - first] = true;
                    far = far.max(at);
                }
            }
        }
        if end > first && self.pays(end, &written, gain - self.kept_fns(end, &fns)) { Some(end) } else { last }
    }

    /// The gain of those of the functions `fns`, by register and maker, that are read past `end`.
    fn kept_fns(&self, end: usize, fns: &[(usize, usize)]) -> i32 {
        let live = |r: usize| self.an.live_in.get(end).is_some_and(|live| live.contains(r));
        let mut kept: Vec<usize> = fns.iter().filter(|f| live(f.0)).map(|f| f.1).collect();
        kept.dedup();
        6 * kept.len() as i32
    }

    /// Whether a stretch up to instruction `end` that writes the registers `written` keeps enough
    /// out of them, of the `gain` values it makes.
    fn pays(&self, end: usize, written: &analyze::RegSet, gain: i32) -> bool {
        let kept = |r: &usize| self.an.live_in.get(end).is_some_and(|live| live.contains(*r)) && self.an.kind_in(end, *r) == Kind::Boxed;
        gain >= MIN_GAIN && gain - written.iter().filter(kept).count() as i32 >= MIN_GAIN
    }

    /// Whether instruction `k` does not evaluate on values.
    fn stops(&mut self, k: usize) -> bool {
        if self.stretch.shut.contains(&k) {
            return true;
        }
        self.stretch.stops.resize(self.an.insns.len(), None);
        if let Some(known) = self.stretch.stops[k] {
            return known;
        }
        let stops = self.unfit(k);
        if stops && self.an.reachable[k] {
            let (pc, i) = self.an.insns[k];
            crate::bytecode::jit::log_with(|| format!("{}: {:?} at {pc} is not evaluated", self.p.name, i.op().ok_or(i.opcode())));
        }
        self.stretch.stops[k] = Some(stops);
        stops
    }

    fn unfit(&self, k: usize) -> bool {
        let (pc, i) = self.an.insns[k];
        if i.op() == Some(Op::Call) && self.p.jit.parked_at(pc).is_some() {
            return true;
        }
        if self.p.worn(pc) >= TRIES || self.fixed_slot(pc).is_some() || !self.an.reachable[k] {
            return true;
        }
        if analyze::flow(self.p, pc, &i).0.iter().any(|&t| t <= pc) {
            return true;
        }
        // A counter stays an integer in a register of its own: evaluated, it would become a number, which
        // is an integer for sure only when it is a copy or has 32 bits.
        let whole = match i.op() {
            Some(Op::LoadInt | Op::Move) => true,
            Some(_) => false,
            None => matches!(L::jit_ext(&i), ExtJit::Move { .. } | ExtJit::Int32 { .. }),
        };
        let uses = analyze::op_uses(self.p, &i, self.n());
        let counts = |r: usize| self.an.headers.iter().any(|h| h.pc <= pc && self.an.live_in[self.an.index(h.pc)].contains(r));
        if !whole && self.an.kdef[k][1].iter().any(|r| uses.contains(r) && counts(r)) {
            return true;
        }
        match i.op() {
            Some(Op::PushHandler | Op::PopHandler) => self.an.handlers.is_empty(),
            Some(Op::SetIndex) => L::JIT_TABLE.is_some() || L::JIT_ELEM.and_then(|e| e.set_num_fn(false)).is_none(),
            Some(Op::IterNext) => {
                // SAFETY: a `VmValue` starts with its tag.
                let default_nil = unsafe { *std::ptr::from_ref(&L::Value::default()).cast::<u8>() } == self.spec.nil_tag;
                self.p.jit.steps_resume(pc) || !(default_nil && L::JIT_ELEM.is_some() && L::JIT_SEQUENCE.is_some())
            }
            Some(Op::Add) if self.aot && adds_no_numbers(self.p, pc, &i) => true,
            _ => op_refusal(self.p, pc, i, 0, Within::Points).is_some(),
        }
    }

    /// The block a failed guard of the instruction evaluated goes to: it counts the failure and
    /// goes back to `point`, or to the generic code of the whole stretch.
    pub(super) fn blame(&mut self, point: Option<usize>) -> Block {
        if let Some(&(_, b)) = self.stretch.now.bails.iter().find(|(p, _)| *p == point) {
            return b;
        }
        let b = self.fb.create_block();
        self.stretch.now.bails.push((point, b));
        let cause = self.stretch.cause(None, Reason::Guard);
        self.stretch.blamed.push((b, point, cause));
        b
    }

    /// Whether what was emitted since `kept`, for the instruction evaluated, has guards that may fail.
    pub(super) fn may_fail(&self, kept: &Kept) -> bool {
        let to = |b: Block| self.fb.is_reached(b);
        self.stretch.now.bails.iter().any(|&(_, b)| to(b)) || self.stretch.blamed.iter().skip(kept.blamed).any(|&(b, ..)| to(b))
    }

    /// The block to go to where the branch `i` at `at` of `body` takes, in state `s`, a way it never
    /// went.
    pub(super) fn strange_way(&mut self, body: &Body<'_, L>, s: &State, at: usize, i: Insn, jumped: bool) -> Block {
        let sample = body.q.jit.cell(at + i.len as usize - 1).filter(|_| self.stretch.on);
        let Some(sample) = sample else { return body.bail.get() };
        let b = self.fb.create_block();
        let cause = self.stretch.cause(Some((sample, jumped)), Reason::Guard);
        self.stretch.blamed.push((b, s.point, cause));
        b
    }

    /// The block to go to where `body` goes, in state `s`, another way than the usual ones that it was
    /// evaluated for.
    pub(super) fn unusual_way(&mut self, body: &Body<'_, L>, s: &State) -> Block {
        if !self.stretch.on {
            return body.bail.get();
        }
        let b = self.fb.create_block();
        let mut cause = self.stretch.cause(None, Reason::Guard);
        (cause.spot.pc, cause.spot.level) = (ALL_WAYS, 0);
        self.stretch.blamed.push((b, s.point, cause));
        b
    }

    /// A helper can decline for a transient reason, but a repeated handoff costs as much as
    /// any failed guard. Charge it to the instruction that chose the helper.
    pub(super) fn idle_way(&mut self, s: &State) -> Block {
        self.leave_way(s, Reason::Declined)
    }

    /// A loop polling for work must not wear out its header.
    pub(super) fn poll_way(&mut self, s: &State) -> Block {
        self.leave_way(s, Reason::Poll)
    }

    fn leave_way(&mut self, s: &State, reason: Reason) -> Block {
        let b = self.fb.create_block();
        let cause = self.stretch.cause(None, reason);
        self.stretch.blamed.push((b, s.point, cause));
        b
    }

    /// What counts the guards that fail for `cause`.
    fn miss(&mut self, cause: Cause) -> *const Miss {
        let miss = self.stretch.misses.site(cause, self.stretch.most);
        let at = Rc::as_ptr(&miss);
        self.pins.push(miss);
        at
    }

    /// The code of the blocks [`Tr::blame`] gave out, once all branches to them are there.
    fn leave_blamed(&mut self, tell: Block, generic: Block) {
        let count = self.fb.create_block();
        let site = self.fb.append_block_param(count, PTR);
        for (b, point, cause) in std::mem::take(&mut self.stretch.blamed) {
            if !self.fb.is_reached(b) {
                continue;
            }
            self.fb.switch_to_block(b);
            self.fb.mark_cold();
            let miss = self.miss(cause);
            let at = self.ptrc(miss as i64);
            if let Some(p) = point {
                let to = self.stretch.points[p].block;
                self.fb.jump(to, &[at]);
                continue;
            }
            self.fb.jump(count, &[at]);
        }
        if self.fb.is_reached(count) {
            self.fb.switch_to_block(count);
            self.fb.mark_cold();
            let n = self.fb.load(MemKind::I32, site, 0);
            let one = self.i32c(1);
            let n = self.fb.binary(BinaryOp::Iadd, n, one);
            self.fb.store(MemKind::I32, site, n, 0);
            let most = self.i32c(self.stretch.most.into());
            let due = self.fb.icmp(IntCC::Uge, n, most);
            self.fb.brif(due, tell, &[site], generic, &[]);
        }
    }

    /// Register `r` of the function before the stretch.
    pub(super) fn own_value(&mut self, r: usize) -> Iv {
        match (self.var(r), self.kind(r)) {
            (Some(var), Kind::Num) => Iv::Num(self.fb.use_var(var)),
            (Some(var), Kind::Bool) => Iv::Bool(self.fb.use_var(var)),
            (Some(var), Kind::Int) => {
                let i = self.int_val(r, var);
                Iv::Num(self.fb.convert(ConvOp::FromSint, Type::F64, i))
            }
            _ => Iv::Reg(r),
        }
    }

    /// Whether the ways `edges` meet at `at`, in a stretch with every register read later in one
    /// form (its other registers are forgotten): `Some(true)` with different effects, else with the
    /// same ones pending and one place to go back to. `met`: how their unmade things do, where that is
    /// known.
    pub(super) fn merges(&mut self, body: &Body<'_, L>, edges: &mut [(Block, State)], at: Option<usize>, met: Option<&Met>) -> Option<bool> {
        let one = &edges[0].1;
        let handled = edges[1..].iter().all(|(_, s)| s.handlers == one.handlers && s.popped == one.popped);
        let same = edges[1..].iter().all(|(_, s)| {
            s.writes.len() == one.writes.len()
                && s.writes.iter().zip(&one.writes).all(|(x, y)| x.same(*y))
                && s.point == one.point
                && s.owed.iter().map(|o| o.0).eq(one.owed.iter().map(|o| o.0))
        });
        let apart = !same || edges.iter().any(|(_, s)| s.fresh);
        if !handled || (apart && !(self.stretch.on && body.resumes())) {
            return None;
        }
        let n = one.env.len();
        let Some(live) = self.forget_dead(body, edges, at) else { return Some(apart) };
        if body.own.is_none() {
            return Some(apart);
        }
        let found = if met.is_none() { self.meet(body, edges, &live, On::Here).0 } else { Met::default() };
        let met = met.unwrap_or(&found);
        for r in (0..n).filter(|&r| live.contains(r)) {
            let unmade = |s: &State| matches!(s.env[r], Slot::Val(v) if v.unmade());
            let one_value = match edges[0].1.env[r] {
                Slot::Val(v) => edges.iter().all(|(_, s)| matches!(s.env[r], Slot::Val(w) if w.same(v))),
                _ => false,
            };
            let unknown = edges.iter().any(|(_, s)| matches!(s.env[r], Slot::Unknown));
            if unknown || (edges.iter().any(|(_, s)| unmade(s)) && !one_value) {
                let slots: Vec<Slot> = edges.iter().map(|(_, s)| s.env[r]).collect();
                met.object(&slots)?;
            }
        }
        Some(apart)
    }

    /// Forget what the registers hold that nothing reads from the instruction at `at` of `body` on, where
    /// the ways `edges` of a stretch meet. The others.
    pub(super) fn forget_dead(&mut self, body: &Body<'_, L>, edges: &mut [(Block, State)], at: Option<usize>) -> Option<analyze::RegSet> {
        let live = self.live_at(body, at.filter(|_| self.stretch.on)?);
        for (_, s) in edges {
            for (_, slot) in s.env.iter_mut().enumerate().filter(|&(r, _)| !live.contains(r)) {
                *slot = Slot::Unknown;
            }
        }
        Some(live)
    }

    /// The ways `edges` leave the stretch for the instruction at `t`.
    pub(super) fn leave(&mut self, body: &Body<'_, L>, t: usize, mut edges: Vec<(Block, State)>) {
        if !self.stretch.stuck() && edges.len() > 1 && self.merges(body, &mut edges, Some(t), None).is_some() {
            if let Some(s) = self.merge(body, edges, Some(t)) {
                self.settle(body, t, s);
            }
            return;
        }
        for (b, s) in edges {
            self.fb.switch_to_block(b);
            if self.stretch.stuck() {
                self.fb.jump(body.bail.get(), &[]);
            } else {
                self.settle(body, t, s);
            }
        }
    }

    /// End a way through a stretch in state `s`: do its stores, write the registers read later and
    /// go on at `t`.
    fn settle(&mut self, body: &Body<'_, L>, t: usize, s: State) {
        let last = s.last;
        if let Some(s) = self.ready(body, s, t) {
            let (facts, clean) = (self.facts.clone(), self.clean);
            let bail = self.bail(body, &s);
            if self.settled(bail, t, &s).is_none() {
                crate::bytecode::jit::log_with(|| format!("{}: no way from {last} to {t}", self.p.name));
                self.stretch.fail(last);
                if !self.fb.is_filled() {
                    self.fb.jump(bail, &[]);
                }
            }
            (self.facts, self.clean) = (facts, clean);
        }
        // Leaving out the instruction after the stretch would change nothing.
        if let Some((at, _)) = self.stretch.stuck.as_mut().filter(|(at, _)| *at == t) {
            *at = last;
        }
    }

    fn settled(&mut self, bail: Block, t: usize, s: &State) -> Option<()> {
        let (first, to) = (self.cur, self.an.index(t));
        let live = self.an.live_in[to];
        let mut outs: Vec<(usize, Out)> = Vec::new();
        let mut lists: Vec<(usize, V)> = Vec::new();
        // The registers that keep something not made yet, and the words that is made of.
        let mut unmade: Vec<(usize, Iv)> = Vec::new();
        // The registers whose slots have what is read later already.
        let mut kept = analyze::RegSet::default();
        let mut lent = Lent::default();
        let mut after = s.clone();
        let lost = |r: usize, what: &str| {
            crate::bytecode::jit::log_with(|| format!("register {r} is {what} at {t}"));
        };
        for (r, slot) in s.env.iter().enumerate() {
            if !live.contains(r) {
                continue;
            }
            let v = match *slot {
                Slot::Entry => {
                    kept.insert(r);
                    continue;
                }
                // What it has in its slot is there already, but the code after may want it in a variable.
                Slot::Val(Iv::Reg(x)) if x == r && self.an.kind_in(to, r) == Kind::Boxed => {
                    kept.insert(r);
                    continue;
                }
                Slot::Val(Iv::List(n)) if self.an.kind_in(to, r) == Kind::Boxed => {
                    lists.push((r, n));
                    continue;
                }
                Slot::Val(v) => s.now(v),
                Slot::Unknown => None,
            };
            if let Some(v) = v.filter(|v| v.unmade() && self.an.kind_in(to, r) == Kind::Boxed) {
                if Self::words().and_then(|words| self.lend(s, v, words, bail, &mut lent)).is_none() {
                    lost(r, "an object that is not made here");
                    self.stretch.fail(self.stretch.made_at(v));
                    return None;
                }
                unmade.push((r, v));
                continue;
            }
            let Some(v) = v else {
                lost(r, "unknown");
                return None;
            };
            let Some(mut out) = self.value_out(v, self.an.kind_in(to, r), bail) else {
                lost(r, "of no form to keep");
                return None;
            };
            // The register gets the reference that is there.
            if let (Out::Slot { held, .. }, Some(w)) = (&mut out, v.word()) {
                if after.give(w) {
                    *held = None;
                }
            }
            outs.push((r, out));
        }
        let handlers = !s.handlers.is_empty() || s.popped != 0;
        let entered = if handlers { self.an.handlers.get(first)?.checked_sub(s.popped)? } else { 0 };
        let mut way = Some(bail);
        for (r, v) in unmade {
            let words = Self::words()?;
            let w = self.exist(&mut after, v, words, &lent, &mut way)?;
            let mask = self.i64c(words.layout.payload_mask as i64);
            let handle = self.fb.binary(BinaryOp::Band, w, mask);
            let word = self.i64c(self.unmade_tag(v)?.into());
            let held = (!after.give(w)).then_some((None, handle));
            outs.push((r, Out::Slot { word, payload: Some(handle), held }));
        }
        // No guard past here.
        self.commit(&s.writes)?;
        for (r, n) in lists {
            let (list, tag) = (L::JIT_EACH_LIST?.list, L::JIT_ELEM?.tags.trailing_zeros());
            let f = self.helper(list as usize, &[PTR, PTR], Some(Type::I64));
            let effects = CallEffects::writes(AliasSet::of(crate::bytecode::jit::translate::RC_CLASS));
            let handle = self.fb.call_fn_with(f, &[self.lang, n], effects)[0];
            outs.push((r, Out::Slot { word: self.i64c(tag.into()), payload: Some(handle), held: None }));
        }
        for (_, out) in &outs {
            let Out::Slot { held: Some((counted, handle)), .. } = *out else { continue };
            match counted {
                None => {
                    let ptr = self.i64_to_ptr(handle);
                    self.rc_inc_ptr(ptr);
                }
                Some(counted) => self.retain(counted, handle),
            }
        }
        // The generic code would have released what these held.
        let gone = self.an.dirty[first].minus(&self.an.dirty[to]).minus(&kept);
        let n = self.n();
        let slots: Vec<usize> = outs.iter().filter(|(_, out)| matches!(out, Out::Slot { .. })).map(|o| o.0).collect();
        let gone: Vec<usize> = gone.iter().filter(|&r| r < n && !slots.contains(&r)).collect();
        let held: Vec<usize> = gone.iter().chain(&slots).copied().collect();
        self.drop_regs(&held, false);
        for r in gone {
            self.store_tag(r, self.spec.nil_tag);
            self.facts.forget(r);
        }
        for (r, out) in outs {
            let (kind, v) = match out {
                Out::Num(v) => (Kind::Num, v),
                Out::Int(v) => (Kind::Int, v),
                Out::Bool(v) => (Kind::Bool, v),
                Out::Slot { word, payload, .. } => {
                    let slots = self.slots();
                    if let Some(payload) = payload {
                        self.fb.store(MemKind::I64, slots, payload, Self::roff(r) + PAYLOAD);
                    }
                    self.fb.store(MemKind::I64, slots, word, Self::roff(r));
                    self.facts.forget(r);
                    continue;
                }
            };
            let var = self.var_of(r, kind)?;
            self.fb.def_var(var, v);
        }
        if handlers {
            for (k, h) in s.handlers.iter().enumerate() {
                let at = self.handlers_after(entered + k as u32);
                self.enter_handler(at, h.reg, h.catch);
            }
            let depth = self.handlers_after(entered + s.handlers.len() as u32);
            self.fb.store(PTR_MEM, self.th, depth, self.lay.t_hlen);
        }
        self.give_up(&after.owed);
        self.an.leader[to] = true;
        self.goto(t);
        Some(())
    }

    /// Give up the references `owed` of the code's own.
    pub(super) fn give_up(&mut self, owed: &[(V, PackFns)]) {
        for &(w, words) in owed {
            if self.is_plain(&words.layout, w) {
                continue;
            }
            let on = self.fb.create_block();
            self.release_word(w, words, on);
            self.fb.switch_to_block(on);
        }
    }

    /// Count one more owner of `handle` if `counted`.
    pub(in crate::bytecode::jit::translate) fn retain(&mut self, counted: V, handle: V) {
        let (count, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(counted, count, &[], on, &[]);
        self.fb.switch_to_block(count);
        let ptr = self.i64_to_ptr(handle);
        self.rc_inc_ptr(ptr);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
    }

    /// `v` as a register of kind `kind` holds it.
    pub(super) fn value_out(&mut self, v: Iv, kind: Kind, bail: Block) -> Option<Out> {
        match kind {
            Kind::Num => return Some(Out::Num(self.value_num(v, bail)?)),
            Kind::Int => {
                let x = self.value_num(v, bail)?;
                if let Some(i) = self.fb.func.i64_source(x) {
                    return Some(Out::Int(i));
                }
                // Negative zero is no integer.
                let bits = self.fb.convert(ConvOp::Bitcast, Type::I64, x);
                let nz = self.i64c(i64::MIN);
                let ok = self.fb.icmp(IntCC::Ne, bits, nz);
                self.guard_or(ok, bail);
                return Some(Out::Int(emit::integer_within(&mut self.fb, x, -emit::EXACT, emit::EXACT, bail)));
            }
            Kind::Bool => {
                if let Iv::Bool(b) = v {
                    return Some(Out::Bool(b));
                }
                let ok = self.iv_tag_is(v, <L::Value as VmValue>::BOOL_TAG)?;
                self.guard_or(ok, bail);
                return Some(Out::Bool(match v {
                    Iv::Word(w, _) => {
                        let w = self.fb.convert(ConvOp::Wrap, Type::I32, w);
                        let one = self.i32c(1);
                        self.fb.binary(BinaryOp::Band, w, one)
                    }
                    Iv::Reg(r) => {
                        let s = self.slots();
                        self.fb.load(MemKind::I32U8, s, Self::roff(r) + Self::BOOL)
                    }
                    Iv::Mem(p, o) => self.fb.load(MemKind::I32U8, p, o + Self::BOOL),
                    _ => return None,
                }));
            }
            _ => {}
        }
        let slot = |word, payload| Some(Out::Slot { word, payload, held: None });
        let rc = self.spec.rc?.tags;
        let (base, o) = match v {
            Iv::Num(x) => {
                let bits = self.fb.convert(ConvOp::Bitcast, Type::I64, x);
                return slot(self.i64c(self.spec.num_tag as i64), Some(bits));
            }
            Iv::Nil => return slot(self.i64c(self.spec.nil_tag as i64), None),
            Iv::Bool(b) => {
                let b = self.fb.convert(ConvOp::Uext, Type::I64, b);
                let (word, payload) = self.bool_words(b);
                return slot(word, Some(payload));
            }
            Iv::Word(w, words) => {
                let (word, payload, tag) = self.unpack(words.layout, w, bail)?;
                let counted = match self.counted_word(words.layout, w) {
                    Some((counted, _)) => counted,
                    None => {
                        let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
                        self.in_mask(rc, tag)
                    }
                };
                return Some(Out::Slot { word, payload: Some(payload), held: Some((Some(counted), payload)) });
            }
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) => {
                self.stretch.fail(self.stretch.made_at(v));
                return None;
            }
            Iv::List(_) => return None,
            Iv::Reg(r) => (self.slots(), Self::roff(r)),
            Iv::Mem(p, o) => (p, o),
        };
        let tag = match v {
            Iv::Reg(r) => self.tag(r),
            _ => self.fb.load(MemKind::I32U8, base, o),
        };
        let copies = self.in_mask(rc | self.spec.trivial, tag);
        self.guard_or(copies, bail);
        let word = self.fb.load(MemKind::I64, base, o);
        let payload = self.fb.load(MemKind::I64, base, o + PAYLOAD);
        let counted = self.in_mask(rc, tag);
        Some(Out::Slot { word, payload: Some(payload), held: Some((Some(counted), payload)) })
    }

    /// The tag word, the payload word and the tag of the value the word `w` stands for; to `bail`
    /// for the hole. `None`, with nothing done, for an encoding that has no simple rule for that.
    pub(in crate::bytecode::jit::translate) fn unpack(&mut self, lay: PackLayoutInfo, w: V, bail: Block) -> Option<(V, V, V)> {
        let handles = self.inline_handles_of(lay);
        if let Some(tag) = self.word_tag(&lay, w).filter(|&t| t == lay.num_tag || handles >> t & 1 != 0) {
            let payload = if tag == lay.num_tag { w } else { self.handle_of_word(&lay, w) };
            let (payload, tag) = (payload, self.i64c(tag.into()));
            return Some((tag, payload, tag));
        }
        let known = self.spec.trivial | handles;
        let first = lay.first().filter(|_| lay.tags().is_some_and(|all| all & !known == 0))?;
        let hole = self.i64c(lay.hole as i64);
        let some = self.fb.icmp(IntCC::Ne, w, hole);
        self.guard_or(some, bail);
        let isn = self.word_is_num(lay, w);
        let (shift, first) = (self.i64c(lay.tag_shift.into()), self.i64c(first as i64));
        let top = self.fb.binary(BinaryOp::Ushr, w, shift);
        let above = self.fb.binary(BinaryOp::Isub, top, first);
        let (low, sign) = (self.i64c(7), self.i64c(12));
        let low = self.fb.binary(BinaryOp::Band, above, low);
        let sign = self.fb.binary(BinaryOp::Ushr, above, sign);
        let tag = self.fb.binary(BinaryOp::Bor, low, sign);
        let num = self.i64c(lay.num_tag as i64);
        let tag = self.fb.select(isn, num, tag);
        let mask = self.i64c(lay.payload_mask as i64);
        let mut payload = self.fb.binary(BinaryOp::Band, w, mask);
        let mut word = tag;
        if Self::BOOL != PAYLOAD {
            let one = self.i64c(1);
            let b = self.fb.binary(BinaryOp::Band, w, one);
            let (bool_word, bool_payload) = self.bool_words(b);
            let bool_tag = self.i64c(<L::Value as VmValue>::BOOL_TAG as i64);
            let is_bool = self.fb.icmp(IntCC::Eq, tag, bool_tag);
            word = self.fb.select(is_bool, bool_word, tag);
            payload = self.fb.select(is_bool, bool_payload, payload);
        }
        let payload = self.fb.select(isn, w, payload);
        Some((word, payload, tag))
    }

    /// The word of `v` in the encoding `words`; to `bail` for a value it holds in a form of its
    /// own.
    pub(super) fn word_of(&mut self, v: Iv, words: PackFns, bail: Block) -> Option<V> {
        let lay = words.layout;
        let (base, o) = match v {
            Iv::Word(w, _) => return Some(w),
            Iv::Num(_) | Iv::Nil | Iv::Bool(_) => return self.plain_word(lay, v),
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => return None,
            Iv::Reg(r) => (self.slots(), Self::roff(r)),
            Iv::Mem(p, o) => (p, o),
        };
        let tag = match v {
            Iv::Reg(r) => self.tag(r),
            _ => self.fb.load(MemKind::I32U8, base, o),
        };
        let bool_tag = <L::Value as VmValue>::BOOL_TAG;
        let handles = self.inline_handles_of(lay);
        let empty = 1u64 << self.spec.nil_tag | self.spec.null_tag.map_or(0, |t| 1 << t);
        let known = handles | empty | 1 << bool_tag | 1 << lay.num_tag;
        let ok = self.in_mask(known, tag);
        self.guard_or(ok, bail);
        let bits = self.fb.load(MemKind::I64, base, o + PAYLOAD);
        let x = self.fb.convert(ConvOp::Bitcast, Type::F64, bits);
        let num = self.num_word_of(lay, x);
        let is_num = self.is_tag(tag, lay.num_tag);
        // Per tag, the bits of the word above the payload and which bits of the payload to keep.
        let table = *self.stretch.tops.get_or_insert_with(|| {
            let own = if HANDLE_AS_I64 == MemKind::I64 { u64::MAX } else { u32::MAX.into() };
            let keep = |t: usize| if t < 64 && handles >> t & 1 != 0 { own } else { u64::from(t == bool_tag as usize && Self::BOOL == PAYLOAD) };
            let rows: Box<[[u64; 2]]> = lay.by_tag.iter().enumerate().map(|(t, &top)| [top, keep(t)]).collect();
            let at = rows.as_ptr() as i64;
            self.pins.push(Rc::new(rows));
            at
        });
        let table = self.ptrc(table);
        let row = self.ptrc(16);
        let at = self.i32_to_ptr(tag);
        let at = self.fb.binary(BinaryOp::Imul, at, row);
        let at = self.fb.binary(BinaryOp::Iadd, table, at);
        let (top, keep) = (self.fb.load(MemKind::I64, at, 0), self.fb.load(MemKind::I64, at, 8));
        let mut payload = self.fb.binary(BinaryOp::Band, bits, keep);
        if Self::BOOL != PAYLOAD {
            let b = self.fb.load(MemKind::I64U8, base, o + Self::BOOL);
            let is_bool = self.is_tag(tag, bool_tag);
            payload = self.fb.select(is_bool, b, payload);
        }
        let word = self.fb.binary(BinaryOp::Bor, top, payload);
        Some(self.fb.select(is_num, num, word))
    }

    /// Do the stores `writes`, past the last guard.
    pub(super) fn commit(&mut self, writes: &[Write]) -> Option<()> {
        for w in writes {
            match *w {
                Write::Field { at, word, key, .. } => {
                    let put = L::JIT_FIELD?.set?.plain_put;
                    self.fb.name_field(key.name, |fb| put(fb, at, word));
                }
                Write::Cell { ptr, word, .. } => {
                    let cell = self.spec.cell?;
                    let flags = MemFlags::new(cell.class).stable().writeback();
                    self.fb.store_with(MemKind::I64, ptr, word, (cell.offset)(), flags);
                }
                Write::Elem { at, n, kind } => (L::JIT_ELEM?.view_ref?.put)(&mut self.fb, at, n, kind),
            }
        }
        Some(())
    }

    /// The store of `v`, a value without a handle, into the cell in `c`, which holds none either.
    pub(super) fn cell_store(&mut self, c: Iv, v: Iv, bail: Block) -> Option<Write> {
        let cell = self.spec.cell?;
        let lay = cell.packed?.layout;
        let v = match v {
            Iv::Nil | Iv::Bool(_) => v,
            v => Iv::Num(self.value_num(v, bail)?),
        };
        let word = self.plain_word(lay, v)?;
        let ptr = self.cell_handle(c, bail)?;
        let old = self.fb.load_with(MemKind::I64, ptr, (cell.offset)(), MemFlags::new(cell.class).stable());
        let plain = self.word_holds_no_handle(lay, old);
        self.guard_or(plain, bail);
        let known = if let Iv::Word(w, _) = c { self.fb.func.const_bits(w) } else { None };
        self.guard_unrelied(ptr, known, bail);
        Some(Write::Cell { cell: c, ptr, word })
    }

    /// Whether the instruction after the step `i` at `at` only asks whether there was a value.
    pub(super) fn tested(&self, at: usize, i: &Insn) -> bool {
        let k = self.an.at[at] as usize + 1;
        let next = self.an.insns.get(k).filter(|_| !self.an.leader[k] && self.an.reachable[k]);
        next.is_some_and(|(at, j)| j.a() == i.c() && Self::step_ways(j, *at).is_some())
    }

    /// Where the test `j` at `at` of whether a step found a value goes on with one, and without.
    pub(super) fn step_ways(j: &Insn, at: usize) -> Option<(usize, usize)> {
        let (next, target) = (at + j.len as usize, j.target(at).filter(|&t| t > at)?);
        match j.op()? {
            Op::JumpIfNot => Some((next, target)),
            Op::JumpIf => Some((target, next)),
            _ => None,
        }
    }

    /// Where instruction `k` goes on without a value when it tests whether a step found one. A loop
    /// that did not end yet will.
    fn step_end(&self, k: usize) -> Option<usize> {
        let (at, i) = self.an.insns[k.checked_sub(1)?];
        let (pc, j) = &self.an.insns[k];
        (i.op() == Some(Op::IterNext) && self.tested(at, &i)).then(|| Self::step_ways(j, *pc))?.map(|w| w.1)
    }

    /// `s` after the step `i` (`IterNext`) to the element `to`.
    pub(super) fn sequence_next(&mut self, mut s: State, i: &Insn, to: Element) -> Option<State> {
        let (v, next) = self.element_value(to)?;
        let yes = self.i32c(1);
        Self::set(&mut s, i.b() + 1, Iv::Num(next))?;
        Self::set(&mut s, i.a(), v)?;
        Self::set(&mut s, i.c(), Iv::Bool(yes))?;
        Some(s)
    }

    /// The value of the element `to`, and the position behind it.
    fn element_value(&mut self, to: Element) -> Option<(Iv, V)> {
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
        Some(match to {
            Element::At { word, index } => {
                let one = self.fb.f64const(1.0);
                (Iv::Word(word, es.words), self.fb.binary(BinaryOp::Fadd, index, one))
            }
            Element::Entry { words, pair, position } => {
                let both = words.map(|w| Iv::Word(w, es.words));
                (self.element_of(both, pair)?, position)
            }
            Element::Placed { word, index, position } => {
                let value = match word {
                    Some(w) => self.element_of([Iv::Num(index), Iv::Word(w, es.words)], true)?,
                    None => Iv::Num(index),
                };
                (value, position)
            }
        })
    }

    /// The first `count` values of an iterator that was not made into the registers from `first` on: one that
    /// goes over `over` from the position `from`. To `bail` where it has fewer.
    pub(super) fn unpack_unmade(&mut self, s: &mut State, over: Iv, from: f64, first: usize, count: usize, bail: Block) -> Option<()> {
        let mut position = self.fb.f64const(from);
        for k in 0..count {
            let (to, more) = if from < 0.0 {
                let pair = (L::JIT_SEQUENCE?.pairs)(from);
                self.next_entry(over, Iv::Num(position), pair, bail)?
            } else if from == 0.0 {
                let on = self.value_addr(over, L::JIT_ELEM?.tags, bail)?;
                let (word, more) = self.next_element(on, position, bail)?;
                (Element::At { word, index: position }, more)
            } else {
                self.next_placed(over, Iv::Num(position), from == PLACED, bail)?
            };
            self.guard_or(more, bail);
            let (v, next) = self.element_value(to)?;
            Self::set(s, first + k, v)?;
            position = next;
        }
        Some(())
    }

    /// The first of `both`, or the pair of them.
    fn element_of(&mut self, both: [Iv; 2], pair: bool) -> Option<Iv> {
        if !pair {
            return Some(both[0]);
        }
        let (of, pc) = ((L::JIT_SEQUENCE?.pair)(), self.stretch.step);
        self.stretch.records.push(Record { of, fields: both.to_vec(), pc });
        Some(Iv::Rec(self.stretch.records.len() - 1))
    }

    /// The step of a loop over `seq` that gives the index of the element, `position` being that and what
    /// tells whether it gives the element too, and whether there is one.
    pub(super) fn next_placed(&mut self, seq: Iv, position: Iv, pair: bool, bail: Block) -> Option<(Element, V)> {
        let position = self.value_num(position, bail)?;
        let more = self.fb.f64const(if pair { PLACED } else { PLACE });
        let index = self.fb.binary(BinaryOp::Fsub, position, more);
        let on = self.value_addr(seq, L::JIT_ELEM?.tags, bail)?;
        let (word, there) = if pair {
            let (w, there) = self.next_element(on, index, bail)?;
            (Some(w), there)
        } else {
            // The position must still denote an index alone. Even a hole has
            // one, and only the current length decides whether it is present.
            emit::integer_within(&mut self.fb, index, 0, emit::EXACT, bail);
            let n = (L::JIT_SEQUENCE?.len_native)(&mut self.fb, on, bail);
            (None, self.fb.fcmp(FloatCC::Lt, index, n))
        };
        let one = self.fb.f64const(1.0);
        let position = self.fb.binary(BinaryOp::Fadd, position, one);
        Some((Element::Placed { word, index, position }, there))
    }

    /// The step of a loop over the characters of the text `over` from `position`, and whether there is one.
    pub(super) fn next_character(&mut self, over: Iv, position: Iv, bail: Block) -> Option<(Element, V)> {
        let text = L::JIT_SEQUENCE?.text.filter(|_| !self.aot)?;
        let host = std::ptr::from_ref(self.host?).cast();
        let index = self.value_num(position, bail)?;
        let over = self.word_of(over, Self::words()?, bail)?;
        let (met, past) = (self.fb.create_block(), self.fb.create_block());
        let [word, more] = [Type::I64, Type::I32].map(|ty| self.fb.append_block_param(met, ty));
        let w = (text.at)(&mut self.fb, host, [over, index], past, bail)?;
        let (yes, no, none) = (self.i32c(1), self.i32c(0), self.i64c(0));
        self.fb.jump(met, &[w, yes]);
        self.fb.switch_to_block(past);
        // Reaching the end also happens on every trip of an enclosing loop.
        self.fb.jump(met, &[none, no]);
        self.fb.switch_to_block(met);
        Some((Element::At { word, index }, more))
    }

    /// The word of the element at `index` of the sequence at `on`, and whether there is one.
    pub(super) fn next_element(&mut self, on: V, index: V, bail: Block) -> Option<(V, V)> {
        let seq = L::JIT_SEQUENCE?;
        let (met, past) = (self.fb.create_block(), self.fb.create_block());
        let [word, more] = [Type::I64, Type::I32].map(|ty| self.fb.append_block_param(met, ty));
        let w = (seq.at)(&mut self.fb, on, index, past, bail);
        let (yes, no) = (self.i32c(1), self.i32c(0));
        self.fb.jump(met, &[w, yes]);
        self.fb.switch_to_block(past);
        // Reaching the end belongs to the normal path of an enclosing loop.
        // Marking it cold can send that loop out of its fast copy every time.
        // A missing element before the end still leaves through the guard.
        let n = (seq.len_native)(&mut self.fb, on, bail);
        let end = self.fb.fcmp(FloatCC::Ge, index, n);
        self.guard_or(end, bail);
        let none = self.i64c(0);
        self.fb.jump(met, &[none, no]);
        self.fb.switch_to_block(met);
        Some((word, more))
    }

    /// The step of a loop over the entries of `over` from `position`, and whether there is one.
    pub(super) fn next_entry(&mut self, over: Iv, position: Iv, pair: bool, bail: Block) -> Option<(Element, V)> {
        let words = L::JIT_ELEM.map(|e| e.words).filter(|w| w.layout.word_size == 8)?;
        let entry = L::JIT_SEQUENCE?.entry.filter(|_| !self.aot)?;
        let at = self.value_num(position, bail)?;
        let over = self.word_of(over, words, bail)?;
        let room = Rc::new([const { Cell::new(0u64) }; 2]);
        let to = self.ptrc(room.as_ptr() as i64);
        self.pins.push(room);
        let f = self.helper(entry as usize, &[PTR, Type::I64, Type::F64, Type::I32, PTR], Some(Type::F64));
        let is_pair = self.i32c(pair.into());
        let on = self.fb.create_block();
        let words = [Type::I64; 2].map(|ty| self.fb.append_block_param(on, ty));
        let position = self.fb.append_block_param(on, Type::F64);
        if let Some(step) = L::JIT_SEQUENCE?.step {
            let miss = self.fb.create_block();
            step(&mut self.fb, over, at, pair, on, miss);
            self.fb.switch_to_block(miss);
            self.fb.mark_cold();
        }
        let next = self.fb.call_fn_with(f, &[self.lang, over, at, is_pair, to], CallEffects::writes(AliasSet::of(ROOM_CLASS)))[0];
        let zero = self.fb.f64const(0.0);
        let stands = self.fb.fcmp(FloatCC::Le, next, zero);
        self.guard_or(stands, bail);
        let halves = [0, 8].map(|o| self.fb.load_with(MemKind::I64, to, o, MemFlags::new(ROOM_CLASS)));
        self.fb.jump(on, &[halves[0], halves[1], next]);
        self.fb.switch_to_block(on);
        let zero = self.fb.f64const(0.0);
        let more = self.fb.fcmp(FloatCC::Lt, position, zero);
        Some((Element::Entry { words, pair, position }, more))
    }

    /// Guard that a loop over `v` steps by index.
    pub(super) fn steps_by_index(&mut self, seq: &SequenceSpec<L>, host: &L::JitView, v: Iv, bail: Block) -> Option<()> {
        if let Iv::Rec(r) = v {
            return self.stretch.records[r].of.steps().then(|| (seq.usual)(&mut self.fb, host, &mut self.pins, bail))?;
        }
        let on = self.value_addr(v, L::JIT_ELEM?.tags, bail)?;
        (seq.steps)(&mut self.fb, host, &mut self.pins, on, bail)
    }

    /// The element of the unmade list `r` that `index` names, when that is known; none past the end.
    pub(super) fn unmade_element(&self, r: usize, index: Iv) -> Option<Option<Iv>> {
        let rec = self.stretch.records.get(r)?;
        let elements = rec.fields.get(..rec.of.elements()?)?;
        let Iv::Num(x) = index else { return None };
        let at = f64::from_bits(self.fb.func.const_bits(x)?);
        let k = at as usize;
        (k as f64 == at).then(|| elements.get(k).copied())
    }

    /// The element of the unmade list `r` that the number `index` names, which only the running code knows;
    /// to `bail` when there is none. `None` for a list that is better made.
    pub(super) fn unmade_choice(&mut self, s: &State, r: usize, index: Iv, words: PackFns, bail: Block) -> Option<Iv> {
        let rec = self.stretch.records.get(r)?;
        let elements = rec.fields.get(..rec.of.elements()?).filter(|e| (1..=MOST_CHOICES).contains(&e.len()))?;
        let elements = elements.iter().map(|&v| s.now(v).filter(|v| !v.unmade())).collect::<Option<Vec<_>>>()?;
        let Iv::Num(index) = index else { return None };
        let numbers = elements.iter().all(|v| matches!(v, Iv::Num(_)));
        let mut of = Vec::with_capacity(elements.len());
        for v in elements {
            of.push(match v {
                Iv::Num(x) if numbers => x,
                v => self.word_of(v, words, bail)?,
            });
        }
        let first = self.fb.f64const(0.0);
        let (mut chosen, mut some) = (of[0], self.fb.fcmp(FloatCC::Eq, index, first));
        for (k, &v) in of.iter().enumerate().skip(1) {
            let at = self.fb.f64const(k as f64);
            let this = self.fb.fcmp(FloatCC::Eq, index, at);
            chosen = self.fb.select(this, v, chosen);
            some = self.fb.binary(BinaryOp::Bor, some, this);
        }
        self.guard_or(some, bail);
        Some(if numbers { Iv::Num(chosen) } else { Iv::Word(chosen, words) })
    }

    /// The step `i` of a loop over the unmade list `r` at `position`.
    pub(super) fn unmade_next(&mut self, s: &mut State, i: &Insn, r: usize, position: Iv) -> Option<()> {
        let Some(v) = self.unmade_element(r, position)? else {
            *s = self.sequence_end(s.clone(), i);
            return Some(());
        };
        let Iv::Num(x) = position else { return None };
        let next = f64::from_bits(self.fb.func.const_bits(x)?) + 1.0;
        let (next, yes) = (self.fb.f64const(next), self.i32c(1));
        Self::set(s, i.b() + 1, Iv::Num(next))?;
        Self::set(s, i.a(), v)?;
        Self::set(s, i.c(), Iv::Bool(yes))
    }

    /// The position `v` of a loop over a sequence as a number, and whether it is one: it is a
    /// boolean once there are no more elements.
    pub(super) fn sequence_position(&mut self, v: Iv, bail: Block) -> Option<(V, Option<V>)> {
        if let Iv::Num(x) = v {
            return Some((x, None));
        }
        let words = L::JIT_ELEM.map(|e| e.words).filter(|w| w.layout.word_size == 8)?;
        let yes = self.i32c(1);
        let ended = self.plain_word(words.layout, Iv::Bool(yes))?;
        let w = self.word_of(v, words, bail)?;
        let stands = self.word_is_num(words.layout, w);
        let over = self.fb.icmp(IntCC::Eq, w, ended);
        let ok = self.fb.binary(BinaryOp::Bor, stands, over);
        self.guard_or(ok, bail);
        Some((self.fb.convert(ConvOp::Bitcast, Type::F64, w), Some(stands)))
    }

    /// `s` after the step `i` through the sequence at `on` from `position`, whether there was an
    /// element or not.
    pub(super) fn sequence_either(&mut self, body: &Body<'_, L>, mut s: State, i: &Insn, on: V, position: Iv) -> Option<State> {
        let bail = body.bail.get();
        let (index, stands) = self.sequence_position(position, bail)?;
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
        let lay = es.words.layout;
        let yes = self.i32c(1);
        let (ended, none) = (self.plain_word(lay, Iv::Bool(yes))?, self.plain_word(lay, Iv::Nil)?);
        let n = (L::JIT_SEQUENCE?.len_native)(&mut self.fb, on, bail);
        let mut more = self.fb.fcmp(FloatCC::Lt, index, n);
        if let Some(stands) = stands {
            more = self.fb.binary(BinaryOp::Band, stands, more);
        }
        let (step, done) = (self.fb.create_block(), self.fb.create_block());
        let element = self.fb.append_block_param(done, Type::I64);
        let after = self.fb.append_block_param(done, Type::I64);
        self.fb.brif(more, step, &[], done, &[none, ended]);
        self.fb.switch_to_block(step);
        let w = (es.get)(&mut self.fb, on, index, bail);
        let one = self.fb.f64const(1.0);
        let next = self.fb.binary(BinaryOp::Fadd, index, one);
        let next = self.num_word_of(lay, next);
        self.fb.jump(done, &[w, next]);
        self.fb.switch_to_block(done);
        Self::set(&mut s, i.b() + 1, Iv::Word(after, es.words))?;
        Self::set(&mut s, i.a(), Iv::Word(element, es.words))?;
        Self::set(&mut s, i.c(), Iv::Bool(more))?;
        Some(s)
    }

    /// The first `count` elements of the sequence `v` into the registers from `first` on, nil for those
    /// it does not have.
    pub(super) fn unpack_short(
        &mut self, seq: &crate::bytecode::jit::SequenceSpec<L>, s: &mut State, v: Iv, first: usize, count: usize, bail: Block,
    ) -> Option<()> {
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
        let on = self.value_addr(v, es.tags, bail)?;
        let n = (seq.len_native)(&mut self.fb, on, bail);
        for k in 0..count {
            let (step, done) = (self.fb.create_block(), self.fb.create_block());
            let element = self.fb.append_block_param(done, Type::I64);
            let none = self.plain_word(es.words.layout, Iv::Nil)?;
            let index = self.fb.f64const(k as f64);
            let has = self.fb.fcmp(FloatCC::Lt, index, n);
            self.fb.brif(has, step, &[], done, &[none]);
            self.fb.switch_to_block(step);
            let w = (es.get)(&mut self.fb, on, index, bail);
            self.fb.jump(done, &[w]);
            self.fb.switch_to_block(done);
            Self::set(s, first + k, Iv::Word(element, es.words))?;
        }
        Some(())
    }

    /// Evaluate the instruction `i` at `at` of `body` when it adds so many values to a list that was not
    /// made: whether it does.
    pub(super) fn adds_unmade(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &Insn, bail: Block) -> Option<bool> {
        let (Some(seq), Some(host)) = (L::JIT_SEQUENCE, self.host.filter(|_| self.stretch.on)) else { return Some(false) };
        let (append, extend) = ((seq.append)(i), (seq.extend)(i));
        let Some(to) = append.map(|a| a.0).or(extend.map(|e| e.0)) else { return Some(false) };
        let Iv::Rec(r) = self.read(body, s, to.into())? else { return Some(false) };
        let rec = &self.stretch.records[r];
        if !rec.of.steps() || rec.of.elements() != Some(rec.fields.len()) {
            return Some(false);
        }
        let mut fields = rec.fields.clone();
        if let Some((_, first, count)) = append {
            for k in 0..count {
                fields.push(self.read(body, s, (first + k).into())?);
            }
        } else if let Some((_, from)) = extend {
            let from = self.read(body, s, from.into())?;
            if let Iv::Rec(x) = from {
                if !self.stretch.records[x].of.steps() {
                    return Some(false);
                }
                self.steps_by_index(&seq, host, from, bail)?;
                fields.extend(&self.stretch.records[x].fields);
            } else {
                let count = body.q.jit.count(at + i.len as usize - 1).filter(|n| fields.len() + n <= crate::bytecode::jit::MOST_VALUES);
                let Some(count) = count.filter(|_| !from.unmade() && !self.stretch.wide()) else {
                    // A long or variable run does not fit in the virtual list. Build the
                    // actual result in one call, keeping aliases of the literal together.
                    let Some(copy) = seq.copy.filter(|_| fields.is_empty() && !from.unmade() && !self.aot) else {
                        return Some(false);
                    };
                    let next = at + i.len as usize;
                    let f = copy(self.last_temporary(body, s, next, from));
                    let list = self.word_call(body, s, (at, next, None), f, Some(from), &[])?;
                    s.made.push((Iv::Rec(r), Some(list)));
                    return Some(true);
                };
                self.steps_by_index(&seq, host, from, bail)?;
                fields.extend(self.elements_of(from, count, bail)?);
            }
        }
        self.list_now(s, r, fields, false)?;
        Some(true)
    }

    /// The `count` elements of the list `from`, which has as many.
    pub(super) fn elements_of(&mut self, from: Iv, count: usize, bail: Block) -> Option<Vec<Iv>> {
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
        let on = self.value_addr(from, es.tags, bail)?;
        let (n, now) = (self.fb.f64const(count as f64), (L::JIT_SEQUENCE?.len_native)(&mut self.fb, on, bail));
        let same = self.fb.fcmp(FloatCC::Eq, n, now);
        self.guard_or(same, bail);
        let mut all = Vec::with_capacity(count);
        for k in 0..count {
            let index = self.fb.f64const(k as f64);
            all.push(Iv::Word((es.get)(&mut self.fb, on, index, bail), es.words));
        }
        Some(all)
    }

    /// Have the list `r`, not made yet, have `fields` for its elements, and room for more when it `grows`.
    fn list_now(&mut self, s: &mut State, r: usize, fields: Vec<Iv>, grows: bool) -> Option<()> {
        if fields.len() > crate::bytecode::jit::MOST_VALUES || fields.iter().any(|&v| self.is_hole(v) || self.holds_record(s, v, r)) {
            return None;
        }
        let now = self.stretch.instead(r, (L::JIT_SEQUENCE?.list)(fields.len(), grows), fields);
        s.made.push((Iv::Rec(r), Some(now)));
        Some(())
    }

    /// Have the list `on`, if it is one not made yet with room for `args`, have those behind its last
    /// element, past what `adds` looks at: how many it then has.
    pub(super) fn add_unmade(&mut self, s: &mut State, adds: crate::bytecode::jit::AddsFn, on: Iv, args: &[Iv], bail: Block) -> Option<Option<Iv>> {
        let (Iv::Rec(r), Some(host), true) = (on, self.host, self.stretch.on && !self.aot) else { return Some(None) };
        let rec = &self.stretch.records[r];
        let count = rec.fields.len() + args.len();
        if !rec.of.steps() || rec.of.elements() != Some(rec.fields.len()) || count > crate::bytecode::jit::MOST_VALUES {
            return Some(None);
        }
        let fields: Vec<Iv> = rec.fields.iter().chain(args).copied().collect();
        if fields.iter().any(|&v| self.is_hole(v) || self.holds_record(s, v, r)) {
            return Some(None);
        }
        adds(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, bail)?;
        self.list_now(s, r, fields, true)?;
        Some(Some(Iv::Num(self.fb.f64const(count as f64))))
    }

    /// `s` after the step `i` past the last element of a sequence.
    pub(super) fn sequence_end(&mut self, mut s: State, i: &Insn) -> State {
        let (yes, no) = (self.i32c(1), self.i32c(0));
        s.env[i.b() + 1] = Slot::Val(Iv::Bool(yes));
        s.env[i.a()] = Slot::Val(Iv::Nil);
        s.env[i.c()] = Slot::Val(Iv::Bool(no));
        s
    }

    /// Guard that the instruction of `body` that makes an object of `make` calls the function that made
    /// those before.
    fn made_as_before(&mut self, body: &Body<'_, L>, s: &mut State, make: &RecordMake<L>, bail: Block) -> Option<()> {
        let Some(by) = &make.by else { return Some(()) };
        let f = self.read(body, s, by.reg as usize)?;
        let same = self.iv_is(f, by.word.0, by.word.1)?;
        self.guard_or(same, bail);
        if by.given {
            self.guard_given(bail);
        }
        self.pins.push(Rc::new(make.of.clone()));
        Some(())
    }

    /// Evaluate the instruction of `body` that calls a function to fill the object `make` says: that runs
    /// in place, and the object stays unmade as far as it can.
    pub(super) fn make_filled(&mut self, body: &Body<'_, L>, s: &mut State, make: RecordMake<L>, fill: RecordFill, budget: &mut usize) -> Option<Flow> {
        if !self.stretch.on {
            return None;
        }
        let (q, bail) = (body.q, body.bail.get());
        let (known, call) = (q.filling(fill.call)?, q.insn(fill.call)?);
        self.made_as_before(body, s, &make, bail)?;
        let (dst, nargs) = (make.dst as usize, call.b().checked_sub(1)?);
        let args = (dst + 1..=dst + nargs).map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
        let callee = Iv::Word(self.i64c(known.word as i64), Self::words()?);
        let object = self.record(make.of, Vec::new());
        let site = Site {
            up: body,
            env: s.env.clone(),
            pc: fill.call,
            len: call.len as usize,
            a: call.a(),
            want: call.c() as i32 - 1,
            callee,
            fills: Some(callee),
        };
        let v = self.in_place(body, s, fill.call, known.function(), callee, Some(object), args, Some(site), budget)?.one()?;
        let object = self.filled(s, v, object, bail)?;
        for r in dst + 1..=dst + make.clears as usize {
            Self::set(s, r, Iv::Nil)?;
        }
        Self::set(s, dst, object)?;
        Some(make.next.map_or(Flow::Next, Flow::Goto))
    }

    /// Evaluate the instruction of `body` that makes the object `make` says, unmade.
    pub(super) fn make_record(&mut self, body: &Body<'_, L>, s: &mut State, make: RecordMake<L>) -> Option<Flow> {
        if !self.stretch.on {
            return None;
        }
        let bail = body.bail.get();
        self.made_as_before(body, s, &make, bail)?;
        let mut fields = Vec::with_capacity(make.fields.len());
        for field in &make.fields {
            fields.push(match *field {
                RecordField::Nil => Iv::Nil,
                RecordField::Reg(r) => self.read(body, s, r as usize)?,
                RecordField::Const(k) => self.kept_value(k)?,
                RecordField::Or(r, k) => match self.read(body, s, r as usize)? {
                    Iv::Nil => self.kept_value(k)?,
                    v @ (Iv::Reg(_) | Iv::Word(..) | Iv::Mem(..)) => {
                        let nil = self.iv_tag_is(v, self.spec.nil_tag)?;
                        let zero = self.i32c(0);
                        let given = self.fb.icmp(IntCC::Eq, nil, zero);
                        self.guard_or(given, bail);
                        v
                    }
                    v => v,
                },
            });
        }
        // Reading an element that is not there finds what the list inherits.
        if make.of.elements().is_some() && fields.iter().any(|&v| self.is_hole(v)) {
            return None;
        }
        let object = self.record(make.of, fields);
        let dst = make.dst as usize;
        for r in dst + 1..=dst + make.clears as usize {
            Self::set(s, r, Iv::Nil)?;
        }
        Self::set(s, dst, object)?;
        Some(make.next.map_or(Flow::Next, Flow::Goto))
    }

    /// Whether `v` is known to be the hole of its encoding.
    fn is_hole(&self, v: Iv) -> bool {
        matches!(v, Iv::Word(w, words) if self.fb.func.const_bits(w) == Some(words.layout.hole))
    }

    /// The object of `fields` that is one of `of`, which nothing else makes.
    pub(super) fn record(&mut self, of: Arc<dyn RecordKind>, fields: Vec<Iv>) -> Iv {
        self.stretch.records.push(Record { of, fields, pc: self.stretch.step });
        Iv::Rec(self.stretch.records.len() - 1)
    }

    /// A value that what made a record keeps.
    fn kept_value(&mut self, k: *const L::Value) -> Option<Iv> {
        let word = Self::words()?.word?;
        // SAFETY: the unit has what made the record, and so has the code.
        let (v, word) = unsafe { (&*k, word(k.cast())) };
        self.constant(v, Some(word))
    }

    /// What reading the field `name` of the unmade object `r` gives.
    pub(super) fn record_field(&mut self, s: &State, r: usize, name: FieldName, bail: Block) -> Option<Iv> {
        let rec = &self.stretch.records[r];
        if let Some(at) = rec.of.field(name) {
            return rec.fields.get(at).copied();
        }
        if let Some(n) = rec.of.elements().filter(|_| rec.of.counts(name)) {
            return Some(Iv::Num(self.fb.f64const(n as f64)));
        }
        let (steady, rests) = (rec.of.inherited(std::ptr::from_ref(self.host?).cast(), name)?, rec.of.rests());
        if rests {
            self.guard_given(bail);
        }
        self.steady_value(s, steady, bail)
    }

    /// Have the field `name` of the unmade object `r` hold `v`, for an instruction with the inline cache
    /// `cells`: one that it has or gets.
    pub(super) fn set_record_field(&mut self, s: &mut State, r: usize, name: FieldName, cells: *const Cell<L::Ic>, v: Iv, bail: Block) -> Option<()> {
        // An object in itself could not be made from the inside out.
        if self.holds_record(s, v, r) {
            return None;
        }
        let rec = &self.stretch.records[r];
        let mut fields = rec.fields.clone();
        let now = match rec.of.field(name) {
            Some(at) => {
                *fields.get_mut(at)? = v;
                self.stretch.like(r, fields)
            }
            None => {
                let (of, rests) = (rec.of.grown(std::ptr::from_ref(self.host?).cast(), name, cells.cast())?, rec.of.rests());
                if rests {
                    self.guard_given(bail);
                }
                fields.push(v);
                self.stretch.instead(r, of, fields)
            }
        };
        s.made.push((Iv::Rec(r), Some(now)));
        Some(())
    }

    /// Whether making `v` may make the object `r`.
    pub(super) fn holds_record(&self, s: &State, v: Iv, r: usize) -> bool {
        match s.now(v) {
            Some(Iv::Rec(x)) => x == r || self.stretch.records[x].fields.iter().any(|&v| self.holds_record(s, v, r)),
            Some(Iv::Fn(f)) => {
                let of = &self.stretch.fns[f];
                of.upvals.iter().chain(&of.maker).any(|&v| self.holds_record(s, v, r))
            }
            Some(Iv::List(_)) | None => true,
            // A cell gets what it holds last.
            Some(_) => false,
        }
    }
}
