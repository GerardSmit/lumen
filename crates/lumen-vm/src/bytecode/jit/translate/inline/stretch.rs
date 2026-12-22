//! Stretches: runs of a function's own instructions evaluated on values, the way a callee's body
//! is (see the parent module). What an instruction computes stays a value until a way out of the
//! stretch, where the registers read later are written: the registers in between are never
//! stored, counted or released, and an object nothing outside sees is never made. What the values
//! do not cover is left to the interpreter: a failed guard goes back to the start of the stretch,
//! before it stored anything. The last compile of a function whose guards keep failing has the
//! generic code of the same instructions for that instead.
use super::*;
use super::resume::Point;
use crate::bytecode::jit::{improve, leave_out, leaving, lose, settled, steady_guard, wider, RecordField, RecordKind, RecordMake, AGAIN_WORD};
use crate::bytecode::jit::translate::table::seen_elem_path;
use crate::bytecode::Insn;
use lumen_codegen::ir::ValueDef;
use lumen_codegen::InstData;
use std::cell::RefCell;
use std::rc::Weak;

/// Instructions of the longest stretch.
const MAX_LEN: usize = 160;
/// Code words of all the bodies one stretch runs in place.
const MAX_CALLEE_WORDS: usize = 400;
/// Times the stretches of one function are planned again without an instruction that did not
/// qualify.
const MAX_TRIES: usize = 48;
/// Values a stretch keeps out of the registers, at least.
const MIN_GAIN: i32 = 2;
/// What it takes to compile a code word again, in instructions run through the generic code instead.
const WORD_COST: usize = 256;
/// What it takes to leave to the interpreter, in the same.
const LEAVE_COST: usize = 512;
/// Nanoseconds such an instruction takes.
const GENERIC: u64 = 3;
/// Nanoseconds a leaf call takes longer than what it does in place.
const LEAF: u64 = 20;

/// How often an instruction is evaluated with failing guards before it no longer is.
const TRIES: usize = 3;

/// An object a stretch does not make.
pub(super) struct Record {
    pub(super) of: Rc<dyn RecordKind>,
    /// What its fields hold is that of these of `State::cells`.
    pub(super) fields: Vec<usize>,
    /// The instruction of the stretch it is made under.
    pc: usize,
}

/// A function a stretch does not make.
pub(super) struct MadeFn {
    /// The prototype whose `NewClosure` makes it, and of which of its functions.
    pub(super) q: *const u8,
    pub(super) child: usize,
    /// `Body::depth` and `Body::words` of the body that makes it.
    pub(super) level: usize,
    pub(super) words: Option<V>,
    pub(super) upvals: Vec<Iv>,
    /// The instruction of the stretch it is made under.
    pub(super) pc: usize,
}

/// The failed guards of one instruction of a stretch.
#[repr(C)]
pub(super) struct Miss {
    count: Cell<u32>,
    /// Failures after which their cost is looked at.
    most: u32,
    pc: u32,
    /// The nanoseconds failures before those cost.
    lost: Cell<u64>,
    another_way: Rc<Cell<bool>>,
    code: Rc<Misses>,
}

/// The guards of all the stretches of one compile.
#[derive(Default)]
pub(in crate::bytecode::jit) struct Misses {
    sites: RefCell<Vec<Weak<Miss>>>,
    /// The code was asked to be compiled again.
    told: Cell<bool>,
}

/// What evaluation of the function's stretches keeps between instructions.
pub(in crate::bytecode::jit::translate) struct Stretching {
    /// An instruction of the function is evaluated.
    pub(in crate::bytecode::jit::translate) on: bool,
    pub(super) records: Vec<Record>,
    wide: bool,
    wider: bool,
    loose: bool,
    /// Whether another try with one more of these set evaluates the instruction in another way.
    another_way: Rc<Cell<bool>>,
    /// The instruction each cell that was not made, and each field of such an object, is made under.
    pub(super) cells: Vec<usize>,
    pub(super) fns: Vec<MadeFn>,
    pub(super) points: Vec<Point>,
    /// `analyze::live_before` of the prototypes run in place.
    pub(super) lives: Vec<(*const u8, Vec<analyze::RegSet>)>,
    /// Where the failed guards of the instruction evaluated go, by the point they go back to, and
    /// the instruction's `Miss`.
    bails: Vec<(Option<usize>, Block)>,
    miss: Option<*const Miss>,
    /// See `ProtoJit::plain_pcs`.
    plain: Vec<u32>,
    /// Instructions no stretch evaluates, and those that can only start one.
    shut: Vec<usize>,
    starts: Vec<usize>,
    tries: usize,
    /// The last stretch: the generic code of its instructions starts none.
    first: usize,
    end: usize,
    /// Instructions between that are not evaluated.
    pub(super) holes: Vec<usize>,
    /// Whether an instruction stops a stretch, once known.
    stops: Vec<Option<bool>>,
    preds: Option<Rc<Vec<Vec<u32>>>>,
    /// The pc evaluated last.
    pub(super) step: usize,
    /// The first pc that did not evaluate, and whether for the ways that meet there.
    stuck: Option<(usize, bool)>,
    /// The blocks failed guards go to, the point they go back to and what counts them.
    blamed: Vec<(Block, Option<usize>, *const Miss)>,
    misses: Rc<Misses>,
    /// `Miss::most` of the stretch evaluated.
    most: u32,
}

impl Stretching {
    pub(in crate::bytecode::jit::translate) fn new(plain: Vec<u32>) -> Stretching {
        Stretching {
            on: false,
            records: Vec::new(),
            wide: false,
            wider: false,
            loose: false,
            another_way: Rc::default(),
            cells: Vec::new(),
            fns: Vec::new(),
            points: Vec::new(),
            lives: Vec::new(),
            bails: Vec::new(),
            miss: None,
            plain,
            shut: Vec::new(),
            starts: Vec::new(),
            tries: 0,
            first: 0,
            end: 0,
            holes: Vec::new(),
            stops: Vec::new(),
            preds: None,
            step: 0,
            stuck: None,
            blamed: Vec::new(),
            misses: Rc::default(),
            most: 0,
        }
    }

    /// Whether instruction `k` was evaluated, its own code left to failed guards.
    pub(in crate::bytecode::jit::translate) fn behind(&self, k: usize) -> bool {
        (self.first..self.end).contains(&k) && !self.holes.contains(&k)
    }

    pub(in crate::bytecode::jit::translate) fn misses(&self) -> Rc<Misses> {
        self.misses.clone()
    }

    pub(super) fn stuck(&self) -> bool {
        self.stuck.is_some()
    }

    /// How often the guards of the instruction at `pc` were found to fail.
    pub(super) fn failed(&self, pc: usize) -> usize {
        self.plain.iter().filter(|&&p| p as usize == pc).count()
    }

    /// The instruction at `pc` is evaluated next.
    pub(super) fn begin(&mut self, pc: usize) {
        self.step = pc;
        self.wide = self.failed(pc) != 0;
        self.wider = self.failed(pc) > 1;
        self.loose |= self.wide;
        self.another_way = Rc::default();
        self.bails.clear();
        self.miss = None;
    }

    fn choice(&self, made: bool) -> bool {
        if !made {
            self.another_way.set(true);
        }
        made
    }

    /// Whether the instruction evaluated assumes nothing that feedback only suggests.
    pub(super) fn wide(&self) -> bool {
        self.choice(self.wide)
    }

    /// Whether it does not assume the kinds of the objects it saw either.
    pub(super) fn wider(&self) -> bool {
        self.choice(self.wider)
    }

    /// Whether values read before it may be nil where numbers are usual.
    pub(super) fn loose(&self) -> bool {
        self.choice(self.loose)
    }

    /// They may from here on.
    pub(super) fn loosen(&mut self) {
        self.loose = true;
    }

    /// The instruction at `pc` does not evaluate.
    pub(super) fn fail(&mut self, pc: usize) {
        self.stuck.get_or_insert((pc, false));
    }

    /// The ways into the instruction at `pc` do not meet.
    pub(super) fn unjoined(&mut self, pc: usize) {
        self.stuck.get_or_insert((pc, true));
    }
}

impl Miss {
    /// What all the failures cost, in code of a function of `words` words.
    fn loss(&self, words: usize) -> u64 {
        self.lost.get() + self.count.get() as u64 * Self::cost(words) / self.most.max(1) as u64
    }

    /// What `Miss::most` failures cost that go on in generic code.
    fn cost(words: usize) -> u64 {
        (words * WORD_COST) as u64 * GENERIC
    }

    /// The guard failed after effects, in code of `p`, whose frame is innermost: when that costs too
    /// much, compile it again with the instruction left out of its stretch.
    pub(super) fn left<L: Lang>(&self, lang: &mut L, th: &mut crate::bytecode::Thread<L>, p: &Proto<L>) {
        self.lost.set(self.lost.get() + leaving(p));
        if !self.code.told.get() && lose(p, leaving(p)) {
            leave_out(lang, th, p, &self.code);
        }
    }
}

impl Misses {
    /// The instructions whose guards fail too much for the code of a function of `words` words, each
    /// as often as it takes to do something about it; the first time only, as the next compile makes
    /// do without them. `asked`: at least the one that fails most.
    pub(in crate::bytecode::jit) fn learn(&self, words: usize, asked: bool) -> Vec<u32> {
        if self.told.replace(true) {
            return Vec::new();
        }
        let sites: Vec<_> = self.sites.borrow().iter().filter_map(Weak::upgrade).map(|m| (m.loss(words), m)).collect();
        let most = sites.iter().map(|s| s.0).max().filter(|_| asked).unwrap_or(u64::MAX);
        let least = (words as u64 * AGAIN_WORD / SHARE).min(most).max(1);
        let failing = sites.iter().filter(|s| s.0 >= least).map(|(_, m)| m);
        failing.flat_map(|m| std::iter::repeat_n(m.pc, if m.another_way.get() { 1 } else { TRIES })).collect()
    }
}

/// The part of what a compile takes that the failures of one guard cost at least to count for it.
const SHARE: u64 = 16;

/// The guards of `miss` failed `Miss::most` times more: when that costs too much, compile the function
/// again with the instruction left out of its stretch. Nonzero once other code is there to go on in.
// SAFETY: native code passes its live frame and a `Miss` its payload owns.
unsafe extern "C" fn unfit<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, miss: *const Miss) -> u32 {
    let miss = &*miss;
    miss.count.set(0);
    let p = &*(*frame).chunk;
    if miss.code.told.get() {
        return u32::from(settled(p));
    }
    miss.lost.set(miss.lost.get() + Miss::cost(p.code.len()));
    if lose(p, Miss::cost(p.code.len())) {
        let c = &*(*frame).interp;
        leave_out(&mut *c.lang, &mut *c.th, p, &miss.code);
    }
    0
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
        if path.covers(seen_elem_path(q, site.last, set, false)) {
            return;
        }
    }
    if site.code.told.get() {
        return;
    }
    let p = &*(*frame).chunk;
    if lose(p, u64::from(site.most) * LEAF) && settled(p) && wider(p) {
        site.code.told.set(true);
        improve(&mut *c.lang, &mut *c.th, p, "another container");
    }
}

/// What a register gets at the end of a stretch.
enum Out {
    Num(V),
    Int(V),
    Bool(V),
    /// The slot's tag word and payload word, and the handle to count, on a condition if one is given.
    Slot { word: V, payload: Option<V>, held: Option<(Option<V>, V)> },
}

/// For an encoding whose tags its top bits (the sign and the four bits above `tag_shift`) tell
/// apart: per sign, the tags by those bits, four bits each; 15 for a word whose tag is not in
/// `known`.
fn tag_tables(lay: &PackLayoutInfo, known: u64) -> Option<[u64; 2]> {
    let mut tables = [u64::MAX; 2];
    let mut seen: Vec<(usize, u64, u64)> = Vec::new();
    for (t, &word) in lay.by_tag.iter().enumerate() {
        if t as u8 == lay.num_tag {
            continue;
        }
        let (sign, at) = ((word >> 63) as usize, word >> lay.tag_shift & 15);
        match seen.iter().find(|s| (s.0, s.1) == (sign, at)) {
            Some(s) if s.2 == word => {
                tables[sign] |= 15 << (4 * at);
                continue;
            }
            Some(_) => return None,
            None => seen.push((sign, at, word)),
        }
        if t < 15 && known >> t & 1 != 0 && word != lay.hole {
            tables[sign] &= !((15 ^ t as u64) << (4 * at));
        }
    }
    Some(tables)
}

impl<L: Lang> Tr<'_, '_, L> {
    /// What counts the leaf calls of the element access at `at` of `q`, compiled for `path`.
    pub(super) fn elem_misses(&mut self, q: &Proto<L>, at: usize, i: &Insn, path: ElemPath) -> V {
        let elem = Some((i.op() == Some(Op::SetIndex), path));
        self.other_site(std::ptr::from_ref(q).cast(), at + i.len as usize - 1, elem, std::ptr::null(), false)
    }

    /// The same of the field read at `at` of `q` with the cache `cells`, whose ways are `full`.
    pub(super) fn field_misses(&mut self, q: *const u8, at: usize, cells: *const u8, full: bool) -> V {
        self.other_site(q, at, None, cells, full)
    }

    fn other_site(&mut self, q: *const u8, last: usize, elem: Option<(bool, ElemPath)>, cells: *const u8, full: bool) -> V {
        let most = if full { 0 } else { (self.p.code.len() * LEAVES) as u32 };
        let site = Rc::new(Other { left: Cell::new(most), most, q, last, elem, cells, code: self.stretch.misses.clone() });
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
        if !fits || !plain || k < self.stretch.end || cfg!(target_family = "wasm") {
            return;
        }
        while let Some(end) = self.stretch_end(k) {
            if self.stretch.tries >= MAX_TRIES {
                return;
            }
            if self.evaluate(k, end) {
                (self.stretch.first, self.stretch.end) = (k, end);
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
        let (lost, least) = if self.left.is_some() { (LEAVE_COST, 32) } else { (end - first, 256) };
        self.stretch.most = (self.p.code.len() * WORD_COST / lost).max(least) as u32;
        let body = Body {
            q: self.p,
            recv: None,
            args: Vec::new(),
            upvals: None,
            made: None,
            words: None,
            bail: Cell::new(generic),
            depth: 0,
            own: Some((pc, end_pc)),
            site: None,
            only: None,
        };
        let (facts, clean) = (self.facts.clone(), self.clean);
        self.stretch.on = true;
        self.run(&body, State::new(self.n()), &mut { MAX_CALLEE_WORDS });
        self.stretch.on = false;
        (self.stretch.wide, self.stretch.wider, self.stretch.loose) = (false, false, false);
        (self.facts, self.clean) = (facts, clean);
        let name = &self.p.name;
        if let Some((stuck, unjoined)) = self.stretch.stuck.take() {
            self.stretch.points.clear();
            self.stretch.blamed.clear();
            self.fb.abandon(mark);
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
            if let Some(left) = &mut self.left {
                left.push(pc as u32);
                self.exit(pc, crate::exec::tier::EXIT_RESUME);
            }
        }
        true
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

    /// Where the stretch from instruction `first` ends (exclusive): the longest run entered only
    /// at its start whose instructions all evaluate on the ways feedback saw taken. `None` when it
    /// would keep next to nothing out of the registers.
    fn stretch_end(&mut self, first: usize) -> Option<usize> {
        let preds = self.predecessors();
        let count = self.an.insns.len();
        let mut reached = vec![false; MAX_LEN + 1];
        reached[0] = true;
        let (mut far, mut end, mut gain) = (first, first, 0i32);
        let mut written = analyze::RegSet::default();
        self.stretch.holes.clear();
        while end < count && end - first < MAX_LEN && end <= far {
            let k = end;
            let (pc, i) = self.an.insns[k];
            let makes = i.op().is_none().then(|| L::jit_record(self.p, pc, &i)).flatten();
            // An instruction that no other follows only ends its way: those past it go on.
            if k != first && far > k && reached[k - first] && analyze::flow(self.p, pc, &i).0.iter().all(|&t| t <= pc) && self.stops(k) {
                self.stretch.holes.push(k);
                end += 1;
                continue;
            }
            let entered = || self.an.headers.iter().any(|h| h.pc == pc) || preds[k].iter().any(|&p| !(first..k).contains(&(p as usize)));
            if k != first && self.an.leader[k] && entered() {
                break;
            }
            if !reached[k - first] {
                end += 1;
                continue;
            }
            if self.stops(k) || (k != first && self.stretch.starts.contains(&k)) {
                break;
            }
            gain += match i.op() {
                Some(Op::Call | Op::NewClosure) => 6,
                Some(Op::NewCell) => 4,
                Some(Op::IterNext) => 3,
                Some(Op::GetField | Op::GetIndex | Op::GetUpvalCell | Op::GetCell | Op::GetGlobal | Op::Eq | Op::Ne) => 1,
                None if makes.is_some() => 6,
                None if L::ext_raises(&i) => {
                    written = written.union(&self.an.defs[k]);
                    end += 1;
                    continue;
                }
                None => 1,
                _ => 0,
            };
            written = written.union(&self.an.defs[k]);
            end += 1;
            let wide = self.stretch.failed(pc) != 0;
            let rare = self.p.rare_way(pc, i).filter(|&t| !wide && self.step_end(k) != Some(t));
            let past = makes.and_then(|m| m.next);
            for t in analyze::flow(self.p, pc, &i).0.into_iter().filter(|&t| rare != Some(t) && past.is_none_or(|p| p == t)) {
                let Some(&at) = self.an.at.get(t).filter(|&&at| at != u32::MAX) else { continue };
                let at = at as usize;
                if at > k && at - first <= MAX_LEN {
                    reached[at - first] = true;
                    far = far.max(at);
                }
            }
        }
        let kept = |r: &usize| self.an.live_in.get(end).is_some_and(|live| live.contains(*r)) && self.an.kind_in(end, *r) == Kind::Boxed;
        let out = written.iter().filter(kept).count() as i32;
        (end > first && gain - out >= MIN_GAIN).then_some(end)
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
        if self.stretch.failed(pc) >= TRIES || self.fixed_slot(pc).is_some() || !self.an.reachable[k] {
            return true;
        }
        if analyze::flow(self.p, pc, &i).0.iter().any(|&t| t <= pc) {
            return true;
        }
        // A counter stays an integer in a register of its own: evaluated, it would become a number.
        let copies = match i.op() {
            Some(Op::LoadInt | Op::Move) => true,
            Some(_) => false,
            None => matches!(L::jit_ext(&i), ExtJit::Move { .. }),
        };
        let uses = analyze::op_uses(self.p, &i, self.n());
        let counts = |r: usize| self.an.headers.iter().any(|h| h.pc <= pc && self.an.live_in[self.an.index(h.pc)].contains(r));
        if !copies && self.an.kdef[k][1].iter().any(|r| uses.contains(r) && counts(r)) {
            return true;
        }
        match i.op() {
            Some(Op::PushHandler | Op::PopHandler) => self.an.handlers.is_empty(),
            Some(Op::SetIndex) => L::JIT_TABLE.is_some() || L::JIT_ELEM.and_then(|e| e.set_num_fn(false)).is_none(),
            Some(Op::IterNext) => {
                // SAFETY: a `VmValue` starts with its tag.
                let default_nil = unsafe { *std::ptr::from_ref(&L::Value::default()).cast::<u8>() } == self.spec.nil_tag;
                !(default_nil && L::JIT_ELEM.is_some() && L::JIT_SEQUENCE.is_some())
            }
            _ => op_refusal(self.p, pc, i, 0, true).is_some(),
        }
    }

    /// The block a failed guard of the instruction evaluated goes to: it counts the failure and
    /// goes back to `point`, or to the generic code of the whole stretch.
    pub(super) fn blame(&mut self, point: Option<usize>) -> Block {
        if let Some(&(_, b)) = self.stretch.bails.iter().find(|(p, _)| *p == point) {
            return b;
        }
        let b = self.fb.create_block();
        self.stretch.bails.push((point, b));
        let miss = match self.stretch.miss {
            Some(miss) => miss,
            None => {
                let miss = Rc::new(Miss {
                    count: Cell::new(0),
                    most: self.stretch.most,
                    pc: self.stretch.step as u32,
                    lost: Cell::new(0),
                    another_way: self.stretch.another_way.clone(),
                    code: self.stretch.misses.clone(),
                });
                self.stretch.misses.sites.borrow_mut().push(Rc::downgrade(&miss));
                let at = Rc::as_ptr(&miss);
                self.pins.push(miss);
                self.stretch.miss = Some(at);
                at
            }
        };
        self.stretch.blamed.push((b, point, miss));
        b
    }

    /// The code of the blocks [`Tr::blame`] gave out, once all branches to them are there.
    fn leave_blamed(&mut self, tell: Block, generic: Block) {
        let count = self.fb.create_block();
        let site = self.fb.append_block_param(count, PTR);
        for (b, point, miss) in std::mem::take(&mut self.stretch.blamed) {
            if !self.fb.is_reached(b) {
                continue;
            }
            self.fb.switch_to_block(b);
            self.fb.mark_cold();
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
    /// same ones pending and one place to go back to.
    pub(super) fn merges(&mut self, body: &Body<'_, L>, edges: &mut [(Block, State)], at: usize) -> Option<bool> {
        let one = &edges[0].1;
        let handled = edges[1..].iter().all(|(_, s)| s.handlers == one.handlers && s.popped == one.popped);
        let same = edges[1..].iter().all(|(_, s)| {
            s.writes.len() == one.writes.len() && s.writes.iter().zip(&one.writes).all(|(x, y)| x.same(*y)) && s.point == one.point
        });
        let apart = !same || edges.iter().any(|(_, s)| s.fresh);
        if !handled || (apart && !(self.stretch.on && body.resumes())) {
            return None;
        }
        let n = one.env.len();
        if !self.stretch.on || (body.own.is_none() && n == 1) {
            return Some(apart);
        }
        let live = self.live_at(body, at);
        for r in 0..n {
            if !live.contains(r) {
                edges.iter_mut().for_each(|(_, s)| s.env[r] = Slot::Unknown);
                continue;
            }
            if body.own.is_none() {
                continue;
            }
            let unmade = |s: &State| matches!(s.env[r], Slot::Val(v) if v.unmade());
            let one_value = match edges[0].1.env[r] {
                Slot::Val(v) => edges.iter().all(|(_, s)| matches!(s.env[r], Slot::Val(w) if w.same(v))),
                _ => false,
            };
            let unknown = edges.iter().any(|(_, s)| matches!(s.env[r], Slot::Unknown));
            if unknown || (edges.iter().any(|(_, s)| unmade(s)) && !one_value) {
                return None;
            }
        }
        Some(apart)
    }

    /// The ways `edges` leave the stretch for the instruction at `t`.
    pub(super) fn leave(&mut self, body: &Body<'_, L>, t: usize, mut edges: Vec<(Block, State)>) {
        if !self.stretch.stuck() && edges.len() > 1 && self.merges(body, &mut edges, t).is_some() {
            if let Some(s) = self.merge(body, edges, t) {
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
        let lost = |r: usize, what: &str| {
            crate::bytecode::jit::log_with(|| format!("register {r} is {what} at {t}"));
        };
        for (r, slot) in s.env.iter().enumerate() {
            if !live.contains(r) {
                continue;
            }
            let v = match *slot {
                Slot::Entry => continue,
                Slot::Val(Iv::Reg(x)) if x == r => continue,
                Slot::Val(v) => s.now(v),
                Slot::Unknown => None,
            };
            let Some(v) = v else {
                lost(r, "unknown");
                return None;
            };
            let Some(out) = self.value_out(v, self.an.kind_in(to, r), bail) else {
                lost(r, "of no form to keep");
                return None;
            };
            outs.push((r, out));
        }
        let handlers = !s.handlers.is_empty() || s.popped != 0;
        let entered = if handlers { self.an.handlers.get(first)?.checked_sub(s.popped)? } else { 0 };
        if !s.handlers.is_empty() {
            let depth = self.handlers_after(entered + s.handlers.len() as u32);
            let most = self.fb.load(PTR_MEM, self.th, self.lay.t_hcap);
            let room = self.fb.icmp(IntCC::Ule, depth, most);
            self.guard_or(room, bail);
        }
        // No guard past here.
        self.commit(&s.writes)?;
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
        let gone = self.an.dirty[first].minus(&self.an.dirty[to]);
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
            for (k, &(a, catch)) in s.handlers.iter().enumerate() {
                let at = self.handlers_after(entered + k as u32);
                self.enter_handler(at, a, catch);
            }
            let depth = self.handlers_after(entered + s.handlers.len() as u32);
            self.fb.store(PTR_MEM, self.th, depth, self.lay.t_hlen);
        }
        self.an.leader[to] = true;
        self.goto(t);
        Some(())
    }

    /// Count one more owner of `handle` if `counted`.
    pub(super) fn retain(&mut self, counted: V, handle: V) {
        let (count, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(counted, count, &[], on, &[]);
        self.fb.switch_to_block(count);
        let ptr = self.i64_to_ptr(handle);
        self.rc_inc_ptr(ptr);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
    }

    /// `v` as a register of kind `kind` holds it.
    fn value_out(&mut self, v: Iv, kind: Kind, bail: Block) -> Option<Out> {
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
                let tag = self.fb.convert(ConvOp::Wrap, Type::I32, tag);
                let counted = self.in_mask(rc, tag);
                return Some(Out::Slot { word, payload: Some(payload), held: Some((Some(counted), payload)) });
            }
            Iv::Rec(r) => {
                self.stretch.fail(self.stretch.records[r].pc);
                return None;
            }
            Iv::Cell(c) => {
                self.stretch.fail(self.stretch.cells[c]);
                return None;
            }
            Iv::Fn(f) => {
                self.stretch.fail(self.stretch.fns[f].pc);
                return None;
            }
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
    /// for the hole and for a value whose copy takes more than a count.
    pub(super) fn unpack(&mut self, lay: PackLayoutInfo, w: V, bail: Block) -> Option<(V, V, V)> {
        let known = self.spec.trivial | self.inline_handles_of(lay);
        let [pos, neg] = tag_tables(&lay, known)?;
        let isn = self.word_is_num(lay, w);
        let shift = self.i64c(lay.tag_shift as i64 - 2);
        let at = self.fb.binary(BinaryOp::Ushr, w, shift);
        let nibble = self.i64c(15 << 2);
        let at = self.fb.binary(BinaryOp::Band, at, nibble);
        let zero = self.i64c(0);
        let minus = self.fb.icmp(IntCC::Slt, w, zero);
        let (pos, neg) = (self.i64c(pos as i64), self.i64c(neg as i64));
        let table = self.fb.select(minus, neg, pos);
        let tag = self.fb.binary(BinaryOp::Ushr, table, at);
        let low = self.i64c(15);
        let tag = self.fb.binary(BinaryOp::Band, tag, low);
        let num = self.i64c(lay.num_tag as i64);
        let tag = self.fb.select(isn, num, tag);
        let ok = self.fb.icmp(IntCC::Ne, tag, low);
        self.guard_or(ok, bail);
        let mask = self.i64c(lay.payload_mask as i64);
        let payload = self.fb.binary(BinaryOp::Band, w, mask);
        let one = self.i64c(1);
        let b = self.fb.binary(BinaryOp::Band, w, one);
        let (bool_word, bool_payload) = self.bool_words(b);
        let bool_tag = self.i64c(<L::Value as VmValue>::BOOL_TAG as i64);
        let is_bool = self.fb.icmp(IntCC::Eq, tag, bool_tag);
        let word = self.fb.select(is_bool, bool_word, tag);
        let payload = self.fb.select(is_bool, bool_payload, payload);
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
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) => return None,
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
        // The table outlives the process's code; the guard above keeps the tag in it.
        let table = self.ptrc(lay.by_tag.as_ptr() as i64);
        let eight = self.ptrc(8);
        let at = self.i32_to_ptr(tag);
        let at = self.fb.binary(BinaryOp::Imul, at, eight);
        let at = self.fb.binary(BinaryOp::Iadd, table, at);
        let top = self.fb.load(MemKind::I64, at, 0);
        let handle = self.in_mask(handles, tag);
        let zero = self.i64c(0);
        let own = match HANDLE_AS_I64 {
            MemKind::I64 => bits,
            narrow => self.fb.load(narrow, base, o + PAYLOAD),
        };
        let payload = self.fb.select(handle, own, zero);
        let b = self.fb.load(MemKind::I64U8, base, o + Self::BOOL);
        let is_bool = self.is_tag(tag, bool_tag);
        let payload = self.fb.select(is_bool, b, payload);
        let word = self.fb.binary(BinaryOp::Bor, top, payload);
        Some(self.fb.select(is_num, num, word))
    }

    /// Do the stores `writes`, past the last guard.
    pub(super) fn commit(&mut self, writes: &[Write]) -> Option<()> {
        for w in writes {
            match *w {
                Write::Field { at, word, .. } => (L::JIT_FIELD?.set?.plain_put)(&mut self.fb, at, word),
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

    /// `s` after the step `i` (`IterNext`) through the sequence at `on` to its element at `index`.
    pub(super) fn sequence_next(&mut self, body: &Body<'_, L>, mut s: State, i: &Insn, on: V, index: V) -> Option<State> {
        let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
        let w = (es.get)(&mut self.fb, on, index, body.bail.get());
        let yes = self.i32c(1);
        let one = self.fb.f64const(1.0);
        let next = self.fb.binary(BinaryOp::Fadd, index, one);
        Self::set(&mut s, i.b() + 1, Iv::Num(next))?;
        Self::set(&mut s, i.a(), Iv::Word(w, es.words))?;
        Self::set(&mut s, i.c(), Iv::Bool(yes))?;
        Some(s)
    }

    /// `s` after the step `i` past the last element of a sequence.
    pub(super) fn sequence_end(&mut self, mut s: State, i: &Insn) -> State {
        let (yes, no) = (self.i32c(1), self.i32c(0));
        s.env[i.b() + 1] = Slot::Val(Iv::Bool(yes));
        s.env[i.a()] = Slot::Val(Iv::Nil);
        s.env[i.c()] = Slot::Val(Iv::Bool(no));
        s
    }

    /// Evaluate the instruction of `body` that makes the object `make` says, unmade.
    pub(super) fn make_record(&mut self, body: &Body<'_, L>, s: &mut State, make: RecordMake<L>) -> Option<Flow> {
        if !self.stretch.on {
            return None;
        }
        let bail = body.bail.get();
        if let Some(by) = &make.by {
            let f = self.read(body, s, by.reg as usize)?;
            let same = self.iv_is(f, by.word.0, by.word.1)?;
            self.guard_or(same, bail);
            for &flag in &by.flags {
                let at = self.ptrc(flag as i64);
                steady_guard(&mut self.fb, at, bail);
            }
            self.pins.push(Rc::new(make.of.clone()));
        }
        let mut fields = Vec::with_capacity(make.fields.len());
        for field in &make.fields {
            let v = match field {
                RecordField::Reg(r) => self.read(body, s, *r as usize)?,
                RecordField::Const(k) => self.constant(k),
                RecordField::Or(r, k) => match self.read(body, s, *r as usize)? {
                    Iv::Nil => self.constant(k),
                    v @ (Iv::Reg(_) | Iv::Word(..) | Iv::Mem(..)) => {
                        let nil = self.iv_tag_is(v, self.spec.nil_tag)?;
                        let zero = self.i32c(0);
                        let given = self.fb.icmp(IntCC::Eq, nil, zero);
                        self.guard_or(given, bail);
                        v
                    }
                    v => v,
                },
            };
            let Iv::Cell(k) = self.make_cell(s, v)? else { return None };
            fields.push(k);
        }
        self.stretch.records.push(Record { of: make.of, fields, pc: self.stretch.step });
        let dst = make.dst as usize;
        for r in dst + 1..=dst + make.clears as usize {
            Self::set(s, r, Iv::Nil)?;
        }
        Self::set(s, dst, Iv::Rec(self.stretch.records.len() - 1))?;
        Some(make.next.map_or(Flow::Next, Flow::Goto))
    }

    /// What the fields of the unmade object `r` hold in state `s`; none for one that depends on the
    /// way.
    pub(super) fn record_fields(&self, s: &State, r: usize) -> Option<Vec<Iv>> {
        let held = |&k: &usize| match s.cells.get(k) {
            Some(&Slot::Val(v)) => s.now(v),
            _ => None,
        };
        self.stretch.records[r].fields.iter().map(held).collect()
    }

    /// What reading the field of the unmade object `r` that constant `k` of `q` names gives.
    pub(super) fn record_field(&mut self, s: &State, r: usize, q: &Proto<L>, k: usize) -> Option<Iv> {
        let (rec, name) = (&self.stretch.records[r], std::ptr::from_ref(q).cast());
        if let Some(at) = rec.of.field(name, k) {
            return match s.cells.get(rec.fields[at])? {
                &Slot::Val(v) => s.now(v),
                _ => None,
            };
        }
        let steady = rec.of.inherited(name, k)?;
        Some(self.steady_value(steady, Self::words()?))
    }

    /// Store `v` in the field of the unmade object `r` that constant `k` of `q` names.
    pub(super) fn set_record_field(&mut self, s: &mut State, r: usize, q: &Proto<L>, k: usize, v: Iv) -> Option<()> {
        let rec = &self.stretch.records[r];
        let to = rec.fields[rec.of.field(std::ptr::from_ref(q).cast(), k)?];
        // An object in itself could not be made from the inside out.
        if self.holds_record(s, v, r) {
            return None;
        }
        *s.cells.get_mut(to)? = Slot::Val(v);
        Some(())
    }

    /// Whether making `v` may make the object `r`.
    fn holds_record(&self, s: &State, v: Iv, r: usize) -> bool {
        let of_cell = |&k: &usize| match s.cells.get(k) {
            Some(&Slot::Val(v)) => self.holds_record(s, v, r),
            _ => true,
        };
        match s.now(v) {
            Some(Iv::Rec(x)) => x == r || self.stretch.records[x].fields.iter().any(of_cell),
            // What these hold may change, also to one that holds them.
            Some(Iv::Cell(_) | Iv::Fn(_)) | None => true,
            Some(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_tell_the_tags_of_words_apart() {
        static TAGS: [u64; 9] = [
            0x7FF9 << 48,
            0x7FFA << 48,
            0x7FFB << 48,
            0x7FFC << 48,
            0,
            0x7FFD << 48,
            0x7FFE << 48,
            0x7FFF << 48,
            0xFFF9 << 48,
        ];
        let lay = PackLayoutInfo {
            word_size: 8,
            payload_mask: (1 << 48) - 1,
            tag_shift: 48,
            canon_nan: 0x7FF8 << 48,
            hole: TAGS[1],
            by_tag: &TAGS,
            bool_tag: 3,
            num_tag: 4,
        };
        let known = 0b1_0100_1101;
        let tables = tag_tables(&lay, known).expect("the tags differ");
        for (t, &w) in TAGS.iter().enumerate().filter(|&(t, _)| t != 4) {
            let found = tables[(w >> 63) as usize] >> (4 * (w >> 48 & 15)) & 15;
            let told = known >> t & 1 != 0 && t != 1;
            assert_eq!(found, if told { t as u64 } else { 15 }, "tag {t}");
        }
    }
}
