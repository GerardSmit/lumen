//! Fields in the typed body. For arguments and loans, try the site's first layout before the shape index.
//! A shared helper checks other layouts and the program's record (see `located.rs`) before leaving for the general body.
//!
//! What was looked up of an object stays true of it as long as its register does and nothing runs that could give it
//! another shape. So the shape and the address of the fields stay in variables beside the register, and the next read
//! begins with those. A field that was found is not looked up again either: its place is known as long.
//! That ends where loans end: [`Typed::plan`] says so, and [`Typed::follow_shapes`] follows it.
use super::*;
use super::loans::{Loans, Plan};
use lumen_codegen::Variable;
use super::super::{borrowed, direct};

/// The SSA variables of what is known of the object in a register, apart from numbers and loans.
const SHAPE: u32 = 1 << 31;
const SLOTS: u32 = 1 << 31 | 1 << 29;
/// With the number of a field of a register: the address where it was found. Among the registers whose object is known,
/// it says that this is known.
const PLACE: u32 = 1 << 31 | 1 << 30;
/// Beside a place that is known: a store found it, so it is one of the object itself, where stores go. What a read
/// found can be in a prototype. A read after a read of the same field mostly needs neither, see `paths.rs`: places are
/// for what follows a store.
pub(super) const OWN: u32 = 1 << 28;

/// Proofs that can reach a join on only some edges. Accessor tests remember
/// one bit. Plain fields can also keep their address until the next barrier.
#[derive(Default)]
pub(super) struct Accessors {
    tests: Vec<(usize, u32, Variable)>,
    fields: BTreeMap<u32, Scalar>,
    addresses: BTreeMap<u32, Address>,
    kept: BTreeMap<usize, Kept>,
    rows: Vec<Row>,
    within: Vec<Within>,
    /// What [`Lower::counts`] gives, or [`UNKNOWN`] when something else can have run since it was read.
    now: Option<Variable>,
}

/// What an instruction found the last time it ran, and for which object, or [`NOBODY`]. It finds the same until something
/// else can have run, or with `counts` for as long as those are what they were then.
#[derive(Clone, Copy)]
pub(in super::super) struct Kept {
    of: Variable,
    found: Variable,
    counts: Option<Counts>,
    /// The first and last instruction of the loop for which this is kept.
    within: (usize, usize),
}

/// Fields that are read of one object after another, each of which has its [`Kept`]. Where all of them were found for the
/// same shape, one look at the shape of the next object is enough for them.
struct Row {
    /// The register of the object.
    on: u32,
    /// The shape for which all were found, or [`NOBODY`].
    of: Variable,
    /// Whether the object that is known in the register has that shape.
    good: Variable,
    members: Vec<usize>,
}

/// A position that the program compares with the length of a container of which it then reads the element there.
struct Within {
    /// The registers of the position and of the length, and the span of the container.
    index: u32,
    length: u32,
    span: usize,
    /// Whether the length is the number of elements that the span has, if it has any, and whether the position is less
    /// than that.
    exact: Variable,
    inside: Variable,
}

#[derive(Clone, Copy)]
struct Counts { then: Variable, now: Variable }

/// The globals never count as far.
const UNKNOWN: i64 = -1;
/// No address, also not the zero that stands for one that is missing.
const NOBODY: i64 = -1;
/// How many instructions of a function keep what they found.
const MOST_KEPT: usize = 24;
/// How many fields of a function keep the shape that their object had the last time and the place of the field there.
const MOST_SHAPES: usize = 12;
/// How many pairs of a position and a length have a [`Within`].
const MOST_LENGTHS: usize = 8;
/// How many instructions a loop can have for which something is kept. All of it stays in registers there.
const LONG: usize = 600;

impl Lower<'_, '_, '_> {
    /// What `find` finds for `of`, an address, or for nothing in particular.
    pub(in super::super) fn found_again(
        &mut self, kept: Option<Kept>, of: Option<Value>, find: impl FnOnce(&mut Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let Some(kept) = kept else { return find(self) };
        let (look, done) = (self.b.create_block(), self.b.create_block());
        let result = self.b.append_block_param(done, Type::I64);
        let of = of.unwrap_or_else(|| self.b.iconst(Type::I64, 1));
        let now = kept.counts.map(|c| self.counts(c.now));
        let (was, found) = (self.b.use_var(kept.of), self.b.use_var(kept.found));
        let mut same = self.b.icmp(IntCC::Eq, was, of);
        if let Some((counts, now)) = kept.counts.zip(now) {
            let then = self.b.use_var(counts.then);
            let still = self.b.icmp(IntCC::Eq, then, now);
            same = self.all(&[same, still]);
        }
        self.b.brif(same, done, &[found], look, &[]);
        self.b.switch_to_block(look);
        let found = find(self)?;
        self.b.def_var(kept.of, of);
        self.b.def_var(kept.found, found);
        if let Some((counts, now)) = kept.counts.zip(now) { self.b.def_var(counts.then, now); }
        self.b.jump(done, &[found]);
        self.b.switch_to_block(done);
        Ok(result)
    }

    /// How often anything changed that lookups or reads of globals rely on, in one word. `now` has it when it is known.
    fn counts(&mut self, now: Variable) -> Value {
        let (read, done) = (self.b.create_block(), self.b.create_block());
        let result = self.b.append_block_param(done, Type::I64);
        let (known, unknown) = (self.b.use_var(now), self.b.iconst(Type::I64, UNKNOWN));
        let missing = self.b.icmp(IntCC::Eq, known, unknown);
        self.b.brif(missing, read, &[], done, &[known]);
        self.b.switch_to_block(read);
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let [changes, writes] = [std::mem::offset_of!(abi::CallStack, changes), std::mem::offset_of!(abi::CallStack, writes)].map(|offset| {
            let at = self.b.load(MemKind::I64, stack, offset as i32);
            let count = self.b.load(MemKind::I32, at, 0);
            self.b.convert(ConvOp::Uext, Type::I64, count)
        });
        let half = self.b.iconst(Type::I64, 32);
        let writes = self.b.binary(Bin::Ishl, writes, half);
        let counts = self.b.binary(Bin::Bor, writes, changes);
        self.b.def_var(now, counts);
        self.b.jump(done, &[counts]);
        self.b.switch_to_block(done);
        result
    }
}

impl Kept {
    fn forget(&self, b: &mut FunctionBuilder<'_>) {
        let (nobody, none) = (b.iconst(Type::I64, NOBODY), b.iconst(Type::I64, 0));
        b.def_var(self.of, nobody);
        for var in [self.found].into_iter().chain(self.counts.map(|c| c.then)) { b.def_var(var, none); }
    }
}

impl Row {
    fn forget(&self, b: &mut FunctionBuilder<'_>) {
        let nobody = b.iconst(Type::I64, NOBODY);
        b.def_var(self.of, nobody);
        set_flag(b, self.good, false);
    }
}

fn set_flag(b: &mut FunctionBuilder<'_>, flag: Variable, value: bool) {
    let value = b.iconst(Type::I32, i64::from(value));
    b.def_var(flag, value);
}

/// The registers `x` and `y` when `op` is a jump on `x < y`, and where control goes when that holds.
fn less(op: &ir::Op, pc: usize) -> Option<(u32, u32, usize)> {
    let ir::Op::BranchCompare { op, lhs, rhs, when, to } = *op else { return None };
    let (x, y, holds) = match op {
        ir::Compare::Lt => (lhs, rhs, true),
        ir::Compare::Gt => (rhs, lhs, true),
        ir::Compare::Ge => (lhs, rhs, false),
        ir::Compare::Le => (rhs, lhs, false),
        _ => return None,
    };
    (to != pc + 1).then(|| (x as u32, y as u32, if when == holds { to } else { pc + 1 }))
}

/// Zero means this edge has no proof. A successful lookup always returns
/// a nonzero address. Keep the corresponding layout too: a different name
/// following this hit must see the same facts as after a fresh lookup.
#[derive(Clone, Copy)]
pub(super) struct Address {
    on: u32,
    word: Variable,
    shape: Variable,
    slots: Variable,
    /// A place used by a store is filled only by a checked own store.
    own: bool,
}

impl Address {
    fn new(b: &mut FunctionBuilder<'_>, on: u32, own: bool) -> Self {
        let [word, shape, slots] = std::array::from_fn(|_| b.declare_var(Type::I64));
        Self { on, word, shape, slots, own }
    }

    fn clear(self, b: &mut FunctionBuilder<'_>) {
        let zero = b.iconst(Type::I64, 0);
        for var in [self.word, self.shape, self.slots] { b.def_var(var, zero); }
    }

    fn save(self, b: &mut FunctionBuilder<'_>, word: Value, fields: borrowed::Fields) {
        b.def_var(self.word, word);
        b.def_var(self.shape, fields.shape);
        b.def_var(self.slots, fields.slots);
    }

    /// The current path proved this exact receiver and name. Restore
    /// the unconditional layout on that arm, and do the lookup on a miss.
    fn probe(self, n: &mut Numbers<'_, '_>, done: Block) {
        let (hit, miss) = (n.b.create_block(), n.b.create_block());
        let word = n.b.use_var(self.word);
        let zero = n.b.iconst(Type::I64, 0);
        let known = n.b.icmp(IntCC::Ne, word, zero);
        n.b.brif(known, hit, &[], miss, &[]);
        n.b.switch_to_block(hit);
        let (shape, slots) = (n.b.use_var(self.shape), n.b.use_var(self.slots));
        n.set(self.on | SHAPE, shape, Type::I64);
        n.set(self.on | SLOTS, slots, Type::I64);
        n.b.jump(done, &[word]);
        n.b.switch_to_block(miss);
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Saved {
    pub scalar: Option<Scalar>,
    pub address: Option<Address>,
    pub kept: Option<Kept>,
}

/// Numeric fields of the receiver can travel beside the proof, one value per register and
/// name. Stores still update the actual object for aliases, exceptions and general code.
#[derive(Clone, Copy)]
pub(super) struct Scalar { on: u32, valid: Variable, value: Variable }

impl Scalar {
    fn clear(self, b: &mut FunctionBuilder<'_>) {
        let no = b.iconst(Type::I32, 0);
        let zero = b.f64const(0.0);
        b.def_var(self.valid, no);
        b.def_var(self.value, zero);
    }

    pub(super) fn set(self, b: &mut FunctionBuilder<'_>, value: Value) {
        let yes = b.iconst(Type::I32, 1);
        b.def_var(self.valid, yes);
        b.def_var(self.value, value);
    }

    /// The slow arm both proves the tag and loads the field. A miss there leaves the typed body.
    pub(super) fn read(self, b: &mut FunctionBuilder<'_>) -> (Block, Value) {
        let (load, join) = (b.create_block(), b.create_block());
        let value = b.append_block_param(join, Type::F64);
        let (valid, kept) = (b.use_var(self.valid), b.use_var(self.value));
        b.brif(valid, join, &[kept], load, &[]);
        b.switch_to_block(load);
        (join, value)
    }
}

impl Accessors {
    pub(super) fn new(l: &mut Lower<'_, '_, '_>, t: &Typed) -> Self {
        let mut sites = vec![];
        if t.lends {
            for (pc, i) in l.f.code.iter().enumerate() {
                let ir::Op::HasAccessor { dst, on, .. } = i.op else { continue };
                if on != dst && l.loops.iter().any(|&(first, last)| (first..=last).contains(&pc)) {
                    sites.push((pc, on as u32, l.b.declare_var(Type::I32)));
                    if sites.len() == 16 { break; }
                }
            }
        }
        let fields = t.scalars.iter().map(|&place| (place, Scalar {
            on: t.object_of(place), valid: l.b.declare_var(Type::I32), value: l.b.declare_var(Type::F64),
        })).collect();
        let mut addresses = BTreeMap::new();
        if t.lends && t.special.values().all(|&rules| rules == t.policy.rules) {
            for (place, own) in t.addresses(l.f) {
                addresses.insert(place, Address::new(&mut l.b, t.object_of(place), own));
            }
        }
        let (mut kept, mut now) = (BTreeMap::new(), None);
        let (mut rows, mut within_length): (Vec<Row>, Vec<Within>) = (vec![], vec![]);
        if t.lends {
            let within = |pc: usize| l.loops.iter().copied().filter(|&(first, last)| (first..=last).contains(&pc) && last - first <= LONG).max_by_key(|&(first, last)| last - first);
            let sites: Vec<_> = l.f.code.iter().enumerate().filter_map(|(pc, i)| {
                let (keeps, counted) = match i.op {
                    ir::Op::GuardInstance { other, .. } => (t.guards.contains(&pc), l.guards_by_count(other)),
                    ir::Op::GetGlobal { .. } => (t.straight.contains(&pc), true),
                    ir::Op::GetInherited { .. } => (t.straight.contains(&pc), false),
                    _ => return None,
                };
                Some((pc, counted, within(pc).filter(|_| keeps)?))
            }).take(MOST_KEPT).collect();
            let size = |pc: usize| l.loops.iter().filter(|&&(first, last)| (first..=last).contains(&pc)).map(|&(first, last)| last - first).min();
            let mut shaped: Vec<_> = t.again.iter().filter(|pc| t.places.get(pc).is_some_and(|p| !addresses.contains_key(p) && !t.scalars.contains(p)))
                .filter_map(|&pc| Some((size(pc)?, pc, within(pc)?))).collect();
            shaped.sort_unstable();
            let shaped = shaped.into_iter().take(MOST_SHAPES).map(|(_, pc, within)| (pc, false, within));
            for (pc, counted, within) in sites.into_iter().chain(shaped) {
                let counts = counted.then(|| Counts { then: l.b.declare_var(Type::I64), now: *now.get_or_insert_with(|| l.b.declare_var(Type::I64)) });
                kept.insert(pc, Kept { of: l.b.declare_var(Type::I64), found: l.b.declare_var(Type::I64), counts, within });
            }
            for mut members in t.rows(kept.iter().filter(|(pc, _)| t.fields.contains_key(pc)).map(|(&pc, kept)| (pc, kept.within))) {
                members.sort_unstable();
                rows.push(Row { on: t.fields[&members[0]].0, of: l.b.declare_var(Type::I64), good: l.b.declare_var(Type::I32), members });
            }
            for (index, length, span) in t.lengths_of_spans(l.f).into_iter().take(MOST_LENGTHS) {
                within_length.push(Within { index, length, span, exact: l.b.declare_var(Type::I32), inside: l.b.declare_var(Type::I32) });
            }
        }
        Self { tests: sites, fields, addresses, kept, rows, within: within_length, now }
    }

    /// Nothing is known any more of the positions in the container of `span`, or in any.
    pub(super) fn forget_positions(&self, b: &mut FunctionBuilder<'_>, span: Option<usize>) {
        for w in self.within.iter().filter(|w| span.is_none_or(|n| w.span == n)) {
            set_flag(b, w.exact, false);
            set_flag(b, w.inside, false);
        }
    }

    /// `r` got another value.
    pub(super) fn wrote(&self, b: &mut FunctionBuilder<'_>, r: u32) {
        for w in &self.within {
            if w.length == r { set_flag(b, w.exact, false); }
            if w.index == r { set_flag(b, w.inside, false); }
        }
    }

    /// `r` has the length of the container of `span`, which has as many elements, or none that it could show.
    pub(super) fn measured(&self, b: &mut FunctionBuilder<'_>, r: u32, span: usize) {
        for w in self.within.iter().filter(|w| w.length == r && w.span == span) { set_flag(b, w.exact, true); }
    }

    /// What the jump `op` at `pc` shows of positions where the integers in `whole` say that they are not negative, and
    /// where control goes then.
    fn shown<'a>(&'a self, op: &ir::Op, pc: usize, whole: &Whole) -> Option<(impl Iterator<Item = &'a Within>, usize)> {
        if self.within.is_empty() { return None; }
        let (index, length, holds) = less(op, pc)?;
        if !whole.contains(&length) || whole.get(index)?.lo < 0 { return None; }
        Some((self.within.iter().filter(move |w| w.index == index && w.length == length), holds))
    }

    /// Control goes from the instruction `op` at `pc` to that at `to`, where a comparison can have shown that a position
    /// is less than a length. `whole` has the integers.
    pub(super) fn compared(&self, b: &mut FunctionBuilder<'_>, op: &ir::Op, (pc, to): (usize, usize), whole: &Whole) {
        let Some((shown, _)) = self.shown(op, pc, whole).filter(|&(_, holds)| holds == to) else { return };
        for w in shown {
            let exact = b.use_var(w.exact);
            b.def_var(w.inside, exact);
        }
    }

    /// Whether the position in `index` is one of an element of `span`, when anything can know.
    pub(super) fn inside(&self, index: u32, span: usize) -> Option<Variable> {
        self.within.iter().find(|w| w.index == index && w.span == span).map(|w| w.inside)
    }

    /// Nothing is known here, and control can come from where none of this has a value.
    pub(super) fn begin(&self, b: &mut FunctionBuilder<'_>) {
        self.clear(b);
        for kept in self.kept.values() { kept.forget(b); }
    }

    /// Control goes from one instruction to another. What is kept for a loop begins with it.
    pub(super) fn pass(&self, b: &mut FunctionBuilder<'_>, from: usize, to: usize) {
        let begins = |within: (usize, usize)| {
            let inside = |pc| (within.0..=within.1).contains(&pc);
            inside(to) && !inside(from)
        };
        for kept in self.kept.values().filter(|kept| begins(kept.within)) { kept.forget(b); }
        for row in self.rows.iter().filter(|row| begins(self.kept[&row.members[0]].within)) { row.forget(b); }
    }

    /// Something else can have run, which ends all this.
    pub(super) fn clear(&self, b: &mut FunctionBuilder<'_>) {
        for address in self.addresses.values() { address.clear(b); }
        for field in self.fields.values() { field.clear(b); }
        for &(_, _, var) in &self.tests {
            let no = b.iconst(Type::I32, 0);
            b.def_var(var, no);
        }
        for kept in self.kept.values().filter(|kept| kept.counts.is_none()) { kept.forget(b); }
        for row in &self.rows { row.forget(b); }
        self.forget_positions(b, None);
        if let Some(now) = self.now {
            let unknown = b.iconst(Type::I64, UNKNOWN);
            b.def_var(now, unknown);
        }
    }

    /// As for field addresses, a call or a release ends the proof. A numeric store through
    /// a checked own slot changes neither the shape nor any accessor. Replacing the receiver
    /// itself invalidates only its tests. The SSA join keeps the answer of the edge taken. A read that releases what its
    /// register had ends it only on the way where that was the last owner, see [`Lower::forget_words`].
    pub(super) fn follow(&self, b: &mut FunctionBuilder<'_>, t: &Typed, pc: usize, plan: Plan, act: &Act, before: &Regs) -> (Option<Variable>, Saved) {
        if self.tests.is_empty() && self.fields.is_empty() && self.addresses.is_empty() && self.kept.is_empty() && self.within.is_empty() { return (None, Saved::default()); }
        let store = t.fields.get(&pc).filter(|(_, src)| src.is_some());
        let stays = match plan {
            Plan::Keep | Plan::Share(..) | Plan::Lend(_) => true,
            Plan::Late | Plan::LendLate(_) => store.is_none(),
            Plan::End => false,
        };
        let Some(u) = uses(act, before, false).filter(|_| stays) else {
            self.clear(b);
            return (None, Saved::default());
        };
        let word = t.stores_word(pc, before);
        for &r in &u.writes { self.wrote(b, r); }
        for row in self.rows.iter().filter(|row| u.writes.contains(&row.on)) { set_flag(b, row.good, false); }
        let mut site = None;
        for &(at, on, var) in &self.tests {
            if u.writes.contains(&on) {
                let no = b.iconst(Type::I32, 0);
                b.def_var(var, no);
            } else if at == pc && plan == Plan::Keep && before.get(&on).is_none_or(|k| k.ty().is_none()) {
                site = Some(var);
            }
        }
        let mut saved = Saved { kept: self.kept.get(&pc).copied(), ..Saved::default() };
        let element = matches!(act, Act::Index { store: true, .. }) || t.tries.get(&pc) == Some(&true);
        for (&place, &a) in &self.addresses {
            // A checked numeric overwrite cannot relocate an own slot.
            // An answer from a prototype can depend on another receiver.
            // An own slot is one with a number as well.
            if u.writes.contains(&a.on) || a.own && word || !a.own && (element || store.is_some_and(|&(on, _)| on != a.on)) {
                a.clear(b);
            } else if t.places.get(&pc) == Some(&place) && !word {
                saved.address = Some(a);
            }
        }
        for (&place, &s) in &self.fields {
            // Different registers can name the same object. Only another slot of this
            // very receiver is independent of a store.
            let here = t.places.get(&pc) == Some(&place);
            let overwritten = u.writes.contains(&s.on);
            if overwritten || element || store.is_some_and(|&(on, _)| on != s.on || here) { s.clear(b); }
            if here && !overwritten && matches!(plan, Plan::Keep | Plan::Late) { saved.scalar = Some(s); }
        }
        (site, saved)
    }
}

/// What is known of the object of a field before the instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Had { Nothing, Object, Place, Own }

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access { Read, ReadNumber, StoreNumber, StoreWord }

/// How many instructions before a store are searched for another use of the field.
const NEAR: usize = 48;

/// Whether the store at `pc` mostly finds the field in the object: the function used it before, or the object comes from
/// elsewhere and there are literals with such a field, as `given` tells.
/// This decides what is worth it: a store that adds a field would leave for the general body every time.
pub(super) fn replaces(f: &ir::Function, pc: usize, given: &dyn Fn(&[u8]) -> bool) -> bool {
    let ir::Op::SetField { on, name, .. } = &f.code[pc].op else { return false };
    let writes = |i: &ir::Inst| {
        let mut written = false;
        i.op.visit(&mut |r, writes| written |= writes && r == *on);
        written
    };
    // A previous round used the field too. The store still checks that it is an own, writable slot.
    for (n, i) in f.code[pc..].iter().take(NEAR).enumerate() {
        if writes(i) { break; }
        if let Some(to) = i.op.target().filter(|&to| to <= pc && pc + n - to < NEAR) {
            if !f.code[to..pc].iter().any(writes) { return true; }
        }
    }
    let known = matches!(name, Const::Text(name) if given(name));
    for i in f.code[..pc].iter().rev().take(NEAR) {
        if writes(i) {
            return known && matches!(i.op, ir::Op::GetField { .. } | ir::Op::GetIndex { .. } | ir::Op::GetCapture { .. } | ir::Op::GetCapturedCell { .. }
                | ir::Op::GetStatic { .. } | ir::Op::GetGlobal { .. } | ir::Op::GetCell { .. } | ir::Op::Next { .. }
                | ir::Op::Attempt { id: ir::Intrinsic::MapGet, .. });
        }
        match &i.op {
            ir::Op::GetField { on: other, name: same, called: false, .. } | ir::Op::SetField { on: other, name: same, .. }
                if other == on && same == name => return true,
            _ => {}
        }
    }
    known && *on < f.params && !(f.traits.method && *on == 0)
}

/// What the store of a register does, by what is known of its value.
pub(super) fn storable(kind: Option<Kind>) -> bool { kind.is_none_or(|k| k == Kind::Num || k.ty().is_none()) }

impl Typed {
    /// Spend the bounded set of loop phis on the innermost uses first.
    /// Outside a loop a second site must be able to use the address.
    fn addresses(&self, f: &ir::Function) -> impl Iterator<Item = (u32, bool)> {
        use std::cmp::Reverse;
        let mut uses = BTreeMap::<u32, (BTreeSet<usize>, bool)>::new();
        for (&pc, &place) in &self.places {
            if self.scalars.contains(&place) { continue; }
            let (sites, own) = uses.entry(place).or_default();
            sites.insert(pc);
            *own |= self.fields[&pc].1.is_some();
        }
        let mut candidates: Vec<_> = uses.into_iter().filter_map(|(place, (sites, own))| {
            let depth = self.carried.get(&place).copied().unwrap_or(0);
            let again = || sites.len() > 1 && super::used::again(f, &sites, self.object_of(place) as usize);
            (depth != 0 || again()).then_some((Reverse(depth), Reverse(sites.len()), place, own))
        }).collect();
        candidates.sort_unstable();
        candidates.into_iter().take(16).map(|(_, _, place, own)| (place, own))
    }

    /// The positions and lengths that the program compares, each with the span of that length, where it also reads at
    /// such a position.
    fn lengths_of_spans(&self, f: &ir::Function) -> BTreeSet<(u32, u32, usize)> {
        let compared: Vec<_> = f.code.iter().enumerate().filter_map(|(pc, i)| less(&i.op, pc)).collect();
        let uses = || self.acts.keys().filter_map(|&pc| Some((pc, self.spans.used(pc)?)));
        let lengths: BTreeSet<_> = uses().filter(|(pc, _)| self.counts.contains(pc))
            .filter_map(|(pc, n)| Some((*writes(self.acts[&pc].first()?)?.first()?, n))).collect();
        let mut pairs = BTreeSet::new();
        for (pc, n) in uses() {
            let ir::Op::GetIndex { key, .. } = f.code[pc].op else { continue };
            pairs.extend(compared.iter().filter(|c| c.0 == key as u32 && lengths.contains(&(c.1, n))).map(|c| (c.0, c.1, n)));
        }
        pairs
    }

    /// The fields among `kept`, given with their loops, that follow another one of the same object there.
    fn rows(&self, kept: impl Iterator<Item = (usize, (usize, usize))>) -> impl Iterator<Item = Vec<usize>> {
        let none = Loans::default();
        let mut rows: Vec<(u32, (usize, usize), Vec<usize>)> = vec![];
        for (pc, within) in kept {
            let on = self.fields[&pc].0;
            let known = self.states.keys().filter(|node| node.1 == pc).all(|node| self.had(pc, self.shapes.get(node).unwrap_or(&none)) != Had::Nothing);
            match rows.iter_mut().rev().find(|row| (row.0, row.1) == (on, within)) {
                Some((_, _, members)) if known => members.push(pc),
                _ => rows.push((on, within, vec![pc])),
            }
        }
        rows.into_iter().map(|(_, _, members)| members).filter(|members| members.len() > 1)
    }

    /// The register of the object, and of the value that is stored, of every field with one way only.
    pub(super) fn find_fields(&mut self, f: &ir::Function) {
        self.fields = self.straight.iter().filter_map(|&pc| match &f.code[pc].op {
            ir::Op::GetField { on, .. } => Some((pc, (*on as u32, None))),
            ir::Op::SetField { on, src, .. } => Some((pc, (*on as u32, Some(*src as u32)))),
            _ => None,
        }).collect();
        let mut numbers: BTreeMap<(u32, &[u8]), u32> = BTreeMap::new();
        for (&pc, &(on, _)) in &self.fields {
            let (ir::Op::GetField { name: Const::Text(name), .. } | ir::Op::SetField { name: Const::Text(name), .. }) = &f.code[pc].op else { continue };
            let next = numbers.len() as u32;
            let n = *numbers.entry((on, &name[..])).or_insert(next);
            if n == next { self.placed.push(on); }
            self.places.insert(pc, PLACE | n);
        }
        // A profitability filter only. The receiver can still be replaced
        // inside the loop, in which case follow() clears its proof.
        // Several backedges to one header (e.g. continue) make one
        // interval. Visit outer headers first and count nesting per use,
        // so uses of a name in sibling loops cannot add to its depth.
        let mut loops = BTreeMap::new();
        for (&last, acts) in &self.acts {
            for first in acts.iter().filter_map(target).filter(|&first| first <= last) {
                loops.insert(first, last);
            }
        }
        let mut depths = BTreeMap::<usize, usize>::new();
        for (first, last) in loops {
            let Some(live) = self.live.get(&first) else { continue };
            for (&pc, &place) in self.places.range(first..=last) {
                let depth = depths.entry(pc).or_default();
                *depth += 1;
                if live.contains(&self.object_of(place)) {
                    let best = self.carried.entry(place).or_default();
                    *best = (*best).max(*depth);
                }
            }
        }
        if !self.special.is_empty() { return; }
        let checked: BTreeSet<_> = f.code.iter().filter_map(|i| match i.op {
            ir::Op::HasAccessor { on, .. } => Some(on as u32),
            _ => None,
        }).collect();
        if checked.is_empty() { return; }
        for (&pc, &place) in &self.places {
            if self.expected.contains(&pc) && checked.contains(&self.object_of(place))
                && self.acts.range(pc..).any(|(_, acts)| acts.iter().filter_map(target).any(|to| to <= pc)) {
                self.scalars.insert(place);
                if self.scalars.len() == 16 { break; }
            }
        }
    }

    /// The register whose object a member of [`Typed::shapes`] is about.
    pub(super) fn object_of(&self, known: u32) -> u32 {
        if known & PLACE == PLACE { self.placed[(known & !(PLACE | OWN)) as usize] } else { known }
    }

    pub(super) fn had(&self, pc: usize, shaped: &Loans) -> Had {
        match (self.fields.get(&pc), self.places.get(&pc)) {
            (Some((on, _)), Some(place)) if shaped.contains(on) && shaped.contains(place) =>
                if shaped.contains(&(place | OWN)) { Had::Own } else { Had::Place },
            (Some((on, _)), _) if shaped.contains(on) => Had::Object,
            _ => Had::Nothing,
        }
    }

    /// What the operation leaves of the registers whose objects are known, when `plan` is what it does to loans.
    pub(super) fn follow_shapes(&self, plan: Plan, act: &Act, pc: usize, before: &Regs, native: bool, reading: super::paths::Reading, shaped: &mut Loans) {
        let Some(u) = uses(act, before, false) else { shaped.clear(); return };
        if matches!(plan, Plan::Late | Plan::LendLate(_) | Plan::End) { shaped.clear(); return; }
        shaped.retain(|&known| !u.writes.contains(&self.object_of(known)));
        // What was read before needed no look at the object.
        if native || !self.reads_straight(pc, before) || reading.is_some_and(|(_, known)| known.is_some()) { return; }
        if let Some(&(on, src)) = self.fields.get(&pc) {
            // The value may have come from a register without looking at the object.
            if u.writes.contains(&on) || src.is_none() && self.places.get(&pc).is_some_and(|p| self.scalars.contains(p)) { return; }
            shaped.insert(on);
            let Some(&place) = self.places.get(&pc) else { return };
            shaped.insert(place);
            if self.stores_word(pc, before) { shaped.retain(|known| known & (PLACE | OWN) != PLACE | OWN); }
            else if src.is_some() { shaped.insert(place | OWN); }
        }
    }
}

impl Lower<'_, '_, '_> {
    /// The jump of the instruction, which can go to `to`, where it compares a position with the exact length of a
    /// container and that has an element there. What reads it needs no look then. Everything else continues here.
    pub(super) fn branch_within(&mut self, to: usize) -> Result<(), String> {
        let o = self.overlay.as_ref().ok_or("no typed body")?;
        let accessors = o.accessors.clone();
        let Some((shown, holds)) = accessors.shown(&self.f.code[self.pc].op, self.pc, &o.whole) else { return Ok(()) };
        let shown: Vec<_> = shown.collect();
        let Some((w, rest)) = shown.split_first() else { return Ok(()) };
        let [sure, out, other] = std::array::from_fn(|_| self.b.create_block());
        let known = self.b.use_var(w.exact);
        self.b.brif(known, sure, &[], other, &[]);
        self.b.switch_to_block(sure);
        set_flag(&mut self.b, w.exact, true);
        for w in rest { set_flag(&mut self.b, w.exact, false); }
        let (index, count) = (self.numbers(other)?.get(w.index, Type::I64), self.span(w.span, spans::COUNT)?);
        let inside = self.b.icmp(IntCC::Ult, index, count);
        let holds = if holds == to { self.at(to)? } else { self.reach(self.out, holds)? };
        self.b.brif(inside, holds, &[], out, &[]);
        self.b.switch_to_block(out);
        self.b.mark_cold();
        self.b.jump(other, &[]);
        self.b.switch_to_block(other);
        for w in &shown { set_flag(&mut self.b, w.exact, false); }
        Ok(())
    }

    /// The address of the word that the field of the current instruction has for the object in `on`. With `had` the
    /// object is known already, and it is known after this in any case. For stores only a slot of the object
    /// itself counts. Control goes to `bail` with nothing changed when the field is not known. The address is kept as `place`.
    pub(super) fn straight_slot(&mut self, on: u32, had: Had, place: Option<u32>, access: Access, saved: Option<Address>, bail: Block) -> Result<Value, String> {
        let own = !matches!(access, Access::Read | Access::ReadNumber);
        if let (Some(place), true) = (place, had == Had::Own || had == Had::Place && !own) { return Ok(self.numbers(bail)?.get(place, Type::I64)); }
        let cached = if let Some(a) = saved {
            debug_assert!(a.on == on && (!own || a.own && access == Access::StoreNumber));
            let done = self.b.create_block();
            let word = self.b.append_block_param(done, Type::I64);
            a.probe(&mut self.numbers(bail)?, done);
            Some((a, done, word))
        } else { None };
        let mut at = self.find_slot(on, had, access, bail)?;
        // Only a successful numeric overwrite leaves an own proof. It
        // establishes writability, presence and a plain old value. Until
        // that proof ends even an alias can only overwrite with a number.
        if access == Access::StoreNumber {
            let (_, _, tag) = self.writable_word(on, at, bail)?;
            let reference = self.int(abi::REF);
            let plain = self.b.icmp(IntCC::Ult, tag, reference);
            self.b.guard(plain, bail);
        }
        if let Some((a, done, word)) = cached {
            if !a.own || own {
                let mut n = self.numbers(bail)?;
                let fields = borrowed::Fields { shape: n.get(on | SHAPE, Type::I64), slots: n.get(on | SLOTS, Type::I64) };
                a.save(n.b, at, fields);
            }
            self.b.jump(done, &[at]);
            self.b.switch_to_block(done);
            at = word;
        }
        if let Some(place) = place { self.numbers(bail)?.set(place, at, Type::I64); }
        Ok(at)
    }

    fn find_slot(&mut self, on: u32, had: Had, access: Access, bail: Block) -> Result<Value, String> {
        let f = self.f;
        let own = !matches!(access, Access::Read | Access::ReadNumber);
        let (ir::Op::GetField { name, .. } | ir::Op::SetField { name, .. }) = &f.code[self.pc].op else { return Err("no field".into()) };
        let name = self.build.pool.add(name);
        let rules = self.build.rule_index(self.rules)?.unwrap_or(0);
        let key = abi::ShapeSlots::key(name, u64::from(rules));
        let kept = self.overlay.as_mut().and_then(|o| o.kept.take()).filter(|_| key.is_some());
        let accessors = self.overlay.as_ref().map(|o| o.accessors.clone());
        let rows = accessors.as_ref().map_or(&[][..], |a| &a.rows);
        let row = kept.and_then(|_| rows.iter().find(|row| row.members.contains(&self.pc)));
        let (other, done) = (self.b.create_block(), self.b.create_block());
        let word = self.b.append_block_param(done, Type::I64);
        // Where the field is found without the help of its row.
        let last = row.filter(|row| row.members.last() == Some(&self.pc));
        let last = last.map(|row| {
            let found = self.b.create_block();
            (row, found, self.b.append_block_param(found, Type::I64))
        });
        let found = last.map_or(done, |(_, found, _)| found);
        let (object, fields) = if had != Had::Nothing {
            let object = self.bits(MemKind::I64, on);
            let mut n = self.numbers(bail)?;
            let fields = borrowed::Fields { shape: n.get(on | SHAPE, Type::I64), slots: n.get(on | SLOTS, Type::I64) };
            if let Some((row, kept)) = row.zip(kept) {
                let next = self.b.create_block();
                let good = self.b.use_var(row.good);
                let found = self.b.use_var(kept.found);
                let at = self.b.binary(Bin::Iadd, fields.slots, found);
                self.b.brif(good, done, &[at], next, &[]);
                self.b.switch_to_block(next);
            }
            (object, fields)
        } else {
            let object = self.object(on, bail);
            for row in rows.iter().filter(|row| row.on == on) { set_flag(&mut self.b, row.good, false); }
            if let Some(kept) = kept {
                let own = borrowed::own_fields(&mut self.b, object);
                if let Some(row) = row { self.kept_slot(on, own, Kept { of: row.of, ..kept }, Some(row.good), true, done, bail)?; }
                self.kept_slot(on, own, kept, None, true, found, bail)?;
            }
            let fields = borrowed::fields(&mut self.b, object, bail);
            let mut n = self.numbers(bail)?;
            n.set(on | SHAPE, fields.shape, Type::I64);
            n.set(on | SLOTS, fields.slots, Type::I64);
            (object, fields)
        };
        if let Some(kept) = kept { self.kept_slot(on, fields, kept, None, false, found, bail)?; }
        if let Some(key) = key {
            // The object can be the end of a chain of loads that goes on with this value.
            let ahead = access == Access::Read && had == Had::Nothing && kept.is_none()
                && ((on as usize) < f.params || self.overlay.as_ref().is_some_and(|o| o.lent.contains(&on)));
            let site = if ahead { self.build.field_site(self.unit, self.pc) } else { 0 };
            let at = borrowed::index_field(&mut self.b, self.ctx, fields, site, key, ahead, borrowed::Probe::Inline, other);
            if let Some(kept) = kept {
                let offset = self.b.binary(Bin::Isub, at, fields.slots);
                self.b.def_var(kept.of, fields.shape);
                self.b.def_var(kept.found, offset);
                if let Some(row) = row { row.forget(&mut self.b); }
            }
            self.b.jump(found, &[at]);
        } else {
            self.b.jump(other, &[]);
        }
        self.b.switch_to_block(other);
        self.b.mark_cold();
        let at = self.locate(object, fields, name, own)?;
        let none = self.b.iconst(Type::I64, 0);
        let some = self.b.icmp(IntCC::Ne, at, none);
        self.b.guard(some, bail);
        self.b.jump(done, &[at]);
        if let Some((row, found, at)) = last {
            self.b.switch_to_block(found);
            let shape = self.numbers(bail)?.get(on | SHAPE, Type::I64);
            let same: Vec<Value> = row.members.iter().map(|pc| {
                let of = self.b.use_var(accessors.as_ref().unwrap().kept[pc].of);
                self.b.icmp(IntCC::Eq, of, shape)
            }).collect();
            let (all, nobody) = (self.all(&same), self.b.iconst(Type::I64, NOBODY));
            let of = self.b.select(all, shape, nobody);
            self.b.def_var(row.of, of);
            self.b.jump(done, &[at]);
        }
        self.b.switch_to_block(done);
        Ok(word)
    }

    /// Go to `done` with the address of the field when `fields` have the shape for which it was found the last time, which
    /// `good` says then. With `noted` that is then also what is known of the object in `on`.
    fn kept_slot(&mut self, on: u32, fields: borrowed::Fields, kept: Kept, good: Option<Variable>, noted: bool, done: Block, bail: Block) -> Result<(), String> {
        let (hit, miss) = (self.b.create_block(), self.b.create_block());
        let shape = self.b.use_var(kept.of);
        let same = self.b.icmp(IntCC::Eq, fields.shape, shape);
        self.b.brif(same, hit, &[], miss, &[]);
        self.b.switch_to_block(hit);
        if let Some(good) = good { set_flag(&mut self.b, good, true); }
        if noted {
            let mut n = self.numbers(bail)?;
            n.set(on | SHAPE, fields.shape, Type::I64);
            n.set(on | SLOTS, fields.slots, Type::I64);
        }
        let offset = self.b.use_var(kept.found);
        let at = self.b.binary(Bin::Iadd, fields.slots, offset);
        self.b.jump(done, &[at]);
        self.b.switch_to_block(miss);
        Ok(())
    }

    /// How the object in `on` takes stores, and the first half and the tag of the word at `at`, which is present.
    fn writable_word(&mut self, on: u32, at: Value, bail: Block) -> Result<(borrowed::Open, Value, Value), String> {
        let object = self.bits(MemKind::I64, on);
        let shape = self.numbers(bail)?.get(on | SHAPE, Type::I64);
        let open = borrowed::open(&mut self.b, object).or_placed(&mut self.b, shape);
        open.check(&mut self.b, bail);
        let hole = self.int(abi::HOLE);
        let old = self.b.load_halves(at, abi::TAG_OFFSET as i32);
        let old_tag = self.b.convert(ConvOp::Wrap, Type::I32, old);
        let present = self.b.icmp(IntCC::Ne, old_tag, hole);
        self.b.guard(present, bail);
        Ok((open, old, old_tag))
    }

    /// Replace a field that the object has by the value of `src`, see [`Typed::plan`]. A number replaces what has no
    /// owner. Anything else replaces everything. Where that was the last owner of what was there, loans have owners while
    /// it goes, and control leaves for the general body when one of them has no other owner after that.
    pub(super) fn straight_store(&mut self, t: &Typed, (on, src): (u32, u32), before: &Regs, had: Had, saved: Option<Address>, bail: Block) -> Result<(), String> {
        let access = if before.get(&src) == Some(&Kind::Num) { Access::StoreNumber } else { Access::StoreWord };
        let at = self.straight_slot(on, had, t.places.get(&self.pc).copied(), access, saved, bail)?;
        if access == Access::StoreNumber {
            let v = self.numbers(bail)?.get(src, Type::F64);
            let tag = self.int(abi::NUM);
            self.put_tag(at, 0, tag);
            self.b.store(MemKind::F64, at, v, abi::BITS_OFFSET as i32);
            return Ok(());
        }
        let (open, old, old_tag) = self.writable_word(on, at, bail)?;
        let reference = self.int(abi::REF);
        let (none, hole) = (self.b.iconst(Type::I64, 0), self.int(abi::HOLE));
        let (head, bits) = match self.loan(src) {
            Some(word) => word,
            None if before.get(&src) == Some(&Kind::Nil) => (none, none),
            None => (self.head(src), self.bits(MemKind::I64, src)),
        };
        let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
        let some = self.b.icmp(IntCC::Ne, tag, hole);
        self.b.guard(some, bail);
        if self.rules.has(Rules::NIL_REMOVES) {
            let nil = self.int(abi::NIL);
            let kept = self.b.icmp(IntCC::Ne, tag, nil);
            self.b.guard(kept, bail);
        }
        let old_bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        // From here on nothing leaves with the store still to do. The new value gets its owner while everything has its
        // old one.
        direct::retain(&mut self.b, tag, bits);
        self.b.store_halves(at, head, abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I64, at, bits, abi::BITS_OFFSET as i32);
        open.forget_natives(&mut self.b);
        let [counted, last, done] = std::array::from_fn(|_| self.b.create_block());
        let held = self.b.icmp(IntCC::Uge, old_tag, reference);
        self.b.brif(held, counted, &[], done, &[]);
        self.b.switch_to_block(counted);
        direct::drop_shared(&mut self.b, old_bits, last);
        self.b.jump(done, &[]);
        self.b.switch_to_block(last);
        self.b.mark_cold();
        let (lent, known) = (self.overlay()?.lent.clone(), self.known.clone());
        let next = t.live.get(&(self.pc + 1)).ok_or("a store at the end")?;
        self.give_owners(|r| next.contains(&r))?;
        // The scratch register is NIL before and after.
        let scratch = self.scratch;
        self.put_word(scratch, old, old_bits);
        self.known.clear();
        self.call(super::super::Service::Clear, scratch, 0, 0, 0)?;
        let owned: Loans = lent.iter().copied().filter(|r| next.contains(r)).collect();
        if !owned.is_empty() {
            let gone = self.b.create_block();
            self.borrow_back(&owned, gone)?;
            self.b.jump(done, &[]);
            self.b.switch_to_block(gone);
            self.b.mark_cold();
            self.known.clear();
            self.overlay()?.lent.clear();
            let regs = self.overlay()?.regs.clone();
            let values = self.held(&regs, |r| next.contains(&r))?;
            self.write_back(&values)?;
            let to = self.general((self.out, self.pc + 1))?;
            self.b.jump(to, &[]);
        } else {
            self.b.jump(done, &[]);
        }
        self.b.switch_to_block(done);
        self.overlay()?.lent = lent;
        self.known = known;
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::ir::{Builder, Op};

    const RULES: Rules = Rules::DOUBLE_NUMBERS;

    pub fn read(b: &mut Builder, dst: usize, on: usize, name: &str) { b.emit(Op::GetField { dst, on, name: Const::text(name), called: false }); }
    pub fn store(b: &mut Builder, on: usize, name: &str, src: usize) { b.emit(Op::SetField { on, name: Const::text(name), src }); }

    /// Numbers are expected everywhere but in what the function captured and in fields with the name `text`.
    pub fn hinted(f: &ir::Function) -> impl Fn(usize, Option<u32>) -> ir::Type + '_ {
        let text = |op: &Op| matches!(op, Op::GetField { name, .. } if *name == Const::text("text"));
        move |pc, r| match r {
            None if text(&f.code[pc].op) => ir::Type::Text,
            None if matches!(f.code[pc].op, Op::GetCapture { .. }) => ir::Type::Any,
            Some(r) if f.code[..pc].iter().any(|i| text(&i.op) && matches!(i.op, Op::GetField { dst, .. } if dst == r as usize)) => ir::Type::Text,
            _ => ir::Type::Num,
        }
    }

    /// The typed body of a function of two parameters, its first state, and the module with it.
    pub fn typed(code: impl FnOnce(&mut Builder)) -> (Typed, usize, ir::Module) { typed_with(code, &|_| vec![]) }

    /// The same where `windows` gives the ways on from what runs in place of instructions.
    pub fn typed_with(code: impl FnOnce(&mut Builder), windows: &dyn Fn(usize) -> Vec<usize>) -> (Typed, usize, ir::Module) {
        let mut b = Builder::new("f", 2);
        code(&mut b);
        let m = ir::Module { init: vec![], functions: vec![b.finish().unwrap()], rules: RULES, ..Default::default() };
        let f = &m.functions[0];
        let flow = Flow::of(f).unwrap();
        let acts = super::super::super::super::twin::acts_of(&m, 0);
        let policy = Policy { rules: RULES, guess: Kind::Num, suspends: false, packed: false, expects: false, converts: None, texts: false };
        let mut t = Typed::of(f, &flow, &acts, policy, &Default::default(), &|_| false, &hinted(f), &|_, _| None).unwrap();
        t.find_loans(f, &ir::live::Ends::of(f), &Around { windows, made: &|_| None, fields: &|_| true, literals: &|_, _| None, warm: &|_| true, given: &|_| false, elements: &|_, _| None, usual: ANY_KIND });
        let start = flow.start();
        (t, start, m)
    }

    #[test]
    fn a_late_inner_loop_gets_an_address_before_earlier_outer_fields() {
        let (t, _, m) = typed(|b| {
            let r = b.reg();
            let outer = b.here();
            for n in 0..16 { read(b, r, 0, &format!("outer{n}")); }
            b.branch(1, true, outer);
            let inner = b.here();
            read(b, r, 0, "inner");
            b.branch(1, true, inner);
            b.branch(1, true, outer);
            b.ret([r]);
        });
        assert_eq!(t.carried[&t.places[&0]], 1);
        assert_eq!(t.carried[&t.places[&17]], 2);
        let kept = t.addresses(&m.functions[0]).collect::<Vec<_>>();
        assert_eq!(kept.len(), 16);
        assert_eq!(kept[0], (t.places[&17], false));
        assert!(!kept.contains(&(t.places[&15], false)));
    }

    #[test]
    fn an_object_is_looked_at_once_until_something_can_change_it() {
        let (t, start, _) = typed(|b| {
            let r = b.regs(4);
            read(b, r, 0, "a");
            read(b, r + 1, 0, "b");
            b.binary(r + 2, ir::Arith::Sub, r, r + 1);
            // A number in a field that is there gives no object another shape.
            store(b, 0, "a", r + 2);
            read(b, r + 3, 0, "c");
            // Nor does anything else.
            store(b, 0, "b", 1);
            read(b, r + 3, 0, "d");
            b.ret([r + 3]);
        });
        assert_eq!(t.fields.keys().copied().collect::<Vec<_>>(), [0, 1, 3, 4, 5, 6]);
        let known: Vec<bool> = (0..7).map(|pc| t.shapes[&(start, pc)].contains(&0)).collect();
        assert_eq!(known, [false, true, true, true, true, true, true]);
        for pc in [0, 1, 3, 4, 5, 6] { assert!(t.falls_back.contains(&(start, pc)), "{pc}"); }
    }

    #[test]
    fn a_field_that_was_found_is_not_looked_up_again() {
        let (t, start, _) = typed(|b| {
            let r = b.regs(4);
            read(b, r, 0, "a");
            read(b, r + 1, 0, "b");
            read(b, r + 2, 0, "a");
            read(b, r + 2, 1, "a");
            b.binary(r + 3, ir::Arith::Sub, r, r + 1);
            store(b, 0, "a", r + 3);
            read(b, r + 3, 0, "a");
            // Another object is there now.
            b.copy(0, 1);
            read(b, r, 0, "a");
            read(b, r + 1, 1, "a");
            b.ret([r, r + 1, r + 2, r + 3]);
        });
        let had: Vec<Had> = t.fields.keys().map(|&pc| t.had(pc, &t.shapes[&(start, pc)])).collect();
        use Had::{Nothing, Object, Own, Place};
        // A store finds the place in the object itself.
        assert_eq!(had[..6], [Nothing, Object, Place, Nothing, Place, Own]);
        assert_eq!(had[6], Nothing);
        assert_eq!(t.placed, [0, 0, 1]);
    }

    #[test]
    fn a_register_that_is_written_and_a_call_end_what_is_known() {
        let (t, start, _) = typed(|b| {
            let r = b.regs(4);
            read(b, r, 0, "a");
            b.copy(0, 1);
            read(b, r + 1, 0, "a");
            b.call(r + 2, 1, [r + 1]);
            read(b, r + 3, 0, "a");
            b.ret([r + 3]);
        });
        let known = |pc: usize| t.shapes[&(start, pc)].contains(&0);
        let reads: Vec<usize> = t.fields.keys().copied().collect();
        assert_eq!(reads.len(), 3);
        for pc in reads { assert!(!known(pc), "{pc}"); }
    }

    #[test]
    fn a_reused_destination_can_guard_the_next_read_of_the_same_object() {
        let (t, start, _) = typed(|b| {
            let r = b.reg();
            read(b, 1, 0, "x");
            read(b, r, 0, "y");
            b.ret([1, r]);
        });
        assert!(!t.vacant((start, 0), 1));
        assert!(t.falls_back.contains(&(start, 0)));
        assert_eq!(t.had(1, &t.shapes[&(start, 1)]), Had::Object);
        assert!(t.vacant((start, 1), 1));
    }

    #[test]
    fn a_last_owner_release_can_move_the_next_field() {
        use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc, Function, Signature, Type::{I32, I64}};
        struct Heap(BufferEnv);
        impl Env for Heap {
            fn load(&mut self, a: u64, n: u32) -> u64 { self.0.load(a, n) }
            fn store(&mut self, a: u64, n: u32, v: u64) { self.0.store(a, n, v); }
            fn call(&mut self, _: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
                assert_eq!(args[2], 1);
                assert_eq!(self.load(32, 4), u64::from(abi::REF));
                assert_eq!(self.load(96, 4), 1);
                // A last-owner callback installs new field storage.
                self.store(32, 8, 0);
                self.store(40, 8, 0);
                self.store(96, 4, 0);
                self.store(64, 8, 160);
                self.store(128, 8, 0);
                Ok(vec![0])
            }
            fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        }
        let mut f = Function::new("release", Signature::new(vec![I64], vec![I64, I64]));
        let clear = f.import_function(Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]), 7);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let regs = b.block_params(entry)[0];
        let [last, next, done] = std::array::from_fn(|_| b.create_block());
        let field = b.append_block_param(done, I64);
        let a = Address::new(&mut b, 0, false);
        let proofs = Accessors { addresses: BTreeMap::from([(PLACE, a)]), ..Default::default() };
        let first = b.load(MemKind::I64, regs, 48);
        a.save(&mut b, first, borrowed::Fields { shape: first, slots: first });
        let before = b.load(MemKind::I64, first, 0);
        let dst = borrowed::word(&mut b, regs, 1);
        direct::vacate(&mut b, dst, next, last);
        b.switch_to_block(last);
        proofs.clear(&mut b);
        let (ctx, index) = (b.iconst(I64, 0), b.iconst(I32, 1));
        direct::release(&mut b, clear, ctx, regs, index, dst);
        b.jump(next, &[]);
        b.switch_to_block(next);
        let mut vars = Vars::new();
        a.probe(&mut Numbers { b: &mut b, vars: &mut vars, whole: None, bail: last, rules: RULES }, done);
        let now = b.load(MemKind::I64, regs, 48);
        b.jump(done, &[now]);
        b.switch_to_block(done);
        let after = b.load(MemKind::I64, field, 0);
        b.ret(&[before, after]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for owners in [1, 2] {
            let mut heap = Heap(BufferEnv { mem: vec![0; 192] });
            heap.store(32, 4, u64::from(abi::REF));
            heap.store(40, 8, 96);
            heap.store(64, 8, 128);
            heap.store(96, 4, owners);
            heap.store(128, 8, 11);
            heap.store(160, 8, 22);
            assert_eq!(run(&f, &mut heap, &[16]).unwrap(), [11, if owners == 1 { 22 } else { 11 }]);
            assert_eq!(heap.load(96, 4), owners - 1);
        }
    }

    #[test]
    fn a_loop_looks_up_a_slot_again_only_on_the_invalidated_arm() {
        use lumen_codegen::{interp::{run, BufferEnv}, Function, Signature};
        let (t, _, _) = typed(|b| {
            b.emit(Op::Nop);
            let r = b.reg();
            read(b, r, 0, "x");
            store(b, 0, "x", 1);
            b.ret([r]);
        });
        let check = |pc, plan, act| {
            let mut f = Function::new("loop", Signature::new(vec![Type::I32], vec![Type::I64; 3]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let invalidate = b.block_params(entry)[0];
            let mut vars = Vars::new();
            let a = Address::new(&mut b, 0, false);
            let proofs = Accessors { addresses: BTreeMap::from([(PLACE, a)]), ..Default::default() };
            let [head, found, branch, change, next, exit] = std::array::from_fn(|_| b.create_block());
            let turn = b.append_block_param(head, Type::I64);
            let word = b.append_block_param(found, Type::I64);
            let one = b.iconst(Type::I64, 1);
            proofs.clear(&mut b);
            b.jump(head, &[one]);
            b.switch_to_block(head);
            a.probe(&mut Numbers { b: &mut b, vars: &mut vars, whole: None, bail: exit, rules: RULES }, found);
            // A miss reports the trip on which the lookup actually ran.
            let offset = b.iconst(Type::I64, 10);
            let shape = b.binary(Bin::Iadd, turn, offset);
            let slots = b.binary(Bin::Iadd, shape, offset);
            a.save(&mut b, turn, borrowed::Fields { shape, slots });
            let mut n = Numbers { b: &mut b, vars: &mut vars, whole: None, bail: exit, rules: RULES };
            n.set(SHAPE, shape, Type::I64);
            n.set(SLOTS, slots, Type::I64);
            b.jump(found, &[turn]);
            b.switch_to_block(found);
            let three = b.iconst(Type::I64, 3);
            let more = b.icmp(IntCC::Ult, turn, three);
            b.brif(more, branch, &[], exit, &[]);
            b.switch_to_block(branch);
            b.brif(invalidate, change, &[], next, &[]);
            b.switch_to_block(change);
            proofs.follow(&mut b, &t, pc, plan, &act, &Regs::new());
            b.jump(next, &[]);
            b.switch_to_block(next);
            let after = b.binary(Bin::Iadd, turn, one);
            b.jump(head, &[after]);
            b.switch_to_block(exit);
            let mut n = Numbers { b: &mut b, vars: &mut vars, whole: None, bail: exit, rules: RULES };
            let (shape, slots) = (n.get(SHAPE, Type::I64), n.get(SLOTS, Type::I64));
            b.ret(&[word, shape, slots]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![] };
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [1, 11, 21]);
            run(&f, &mut env, &[1]).unwrap()
        };
        assert_eq!(check(0, Plan::Keep, Act::Copy(1, 0)), [1, 11, 21]);
        assert_eq!(check(0, Plan::Keep, Act::Copy(0, 1)), [3, 13, 23]);
        // Only the release of a last owner ends it, on its own way.
        assert_eq!(check(0, Plan::Late, Act::Copy(1, 0)), [1, 11, 21]);
        assert_eq!(check(2, Plan::Late, t.acts[&2][0].clone()), [3, 13, 23]);
        assert_eq!(check(0, Plan::End, Act::Unknown), [3, 13, 23]);
    }

    #[test]
    fn a_checked_accessor_survives_only_unchanged_paths() {
        use lumen_codegen::{interp::{run, BufferEnv}, Function, Signature};
        let check = |plan, act| {
            let mut f = Function::new("checked", Signature::new(vec![Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let condition = b.block_params(entry)[0];
            let flag = b.declare_var(Type::I32);
            let tests = Accessors { tests: vec![(2, 0, flag)], ..Default::default() };
            let (t, _, _) = typed(|b| b.ret([0]));
            let yes = b.iconst(Type::I32, 1);
            b.def_var(flag, yes);
            let (other, join) = (b.create_block(), b.create_block());
            b.brif(condition, other, &[], join, &[]);
            b.switch_to_block(other);
            tests.follow(&mut b, &t, 1, plan, &act, &Regs::new());
            b.jump(join, &[]);
            b.switch_to_block(join);
            let hit = b.use_var(flag);
            b.ret(&[hit]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![] };
            assert_eq!(run(&f, &mut env, &[0]).unwrap()[0], 1);
            run(&f, &mut env, &[1]).unwrap()[0]
        };
        assert_eq!(check(Plan::Keep, Act::Set(1, Const::Num(2.0))), 1);
        assert_eq!(check(Plan::Keep, Act::Copy(0, 1)), 0);
        assert_eq!(check(Plan::Late, Act::Copy(1, 2)), 1);
        assert_eq!(check(Plan::Late, Act::Copy(0, 2)), 0);
        assert_eq!(check(Plan::End, Act::Unknown), 0);
    }

    #[test]
    fn only_writes_to_other_fields_of_the_same_receiver_leave_the_number() {
        use lumen_codegen::{interp::{run, BufferEnv}, Function, Signature};
        let (t, _, _) = typed(|b| {
            let r = b.regs(3);
            read(b, r, 0, "x");
            read(b, r + 1, 0, "y");
            read(b, r + 2, 1, "x");
            store(b, 0, "y", r);
            store(b, 0, "x", r);
            store(b, 1, "x", r);
            b.ret([r, r + 1, r + 2]);
        });
        let mut f = Function::new("fields", Signature::new(vec![], vec![Type::I32, Type::I32, Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let s = Scalar { on: 0, valid: b.declare_var(Type::I32), value: b.declare_var(Type::F64) };
        let tests = Accessors { fields: BTreeMap::from([(t.places[&0], s)]), ..Default::default() };
        let v = b.f64const(4.0);
        let mut kept = vec![];
        for pc in 3..6 {
            s.set(&mut b, v);
            tests.follow(&mut b, &t, pc, Plan::Keep, &t.acts[&pc][0], &Regs::new());
            kept.push(b.use_var(s.valid));
        }
        b.ret(&kept);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[]).unwrap(), [1, 0, 0]);
    }

    #[test]
    fn only_a_store_of_a_field_that_was_used_has_one_way() {
        let of = |code: &dyn Fn(&mut Builder)| {
            let mut b = Builder::new("f", 2);
            code(&mut b);
            let end = b.reg();
            b.ret([end]);
            let f = b.finish().unwrap();
            let pc = f.code.iter().rposition(|i| matches!(i.op, Op::SetField { .. })).unwrap();
            [false, true].map(|given| replaces(&f, pc, &|name| given && name == b"x"))
        };
        let given = |code: &dyn Fn(&mut Builder)| match of(code) { [false, given] => given, [true, _] => panic!("without the literal, too") };
        // An object from elsewhere has the fields that literals have, and a new one or the receiver may not.
        assert!(given(&|b| store(b, 0, "x", 1)));
        assert!(given(&|b| { let r = b.reg(); read(b, r, 0, "y"); store(b, r, "x", 1); }));
        assert!(!given(&|b| store(b, 0, "y", 1)));
        assert!(!given(&|b| { b.function().traits.method = true; store(b, 0, "x", 1); }));
        assert!(!given(&|b| { let r = b.reg(); b.emit(Op::New { dst: r, kind: abi::OBJECT, items: vec![] }); store(b, r, "x", 1); }));
        assert!(!given(&|b| { let r = b.reg(); store(b, r, "x", 1); }));
        let of = |code: &dyn Fn(&mut Builder)| of(code)[0];
        assert!(!of(&|b| store(b, 0, "x", 1)));
        assert!(of(&|b| { let head = b.here(); store(b, 0, "x", 1); b.branch(1, true, head); }));
        assert!(!of(&|b| { let head = b.here(); b.copy(0, 1); store(b, 0, "x", 1); b.branch(1, true, head); }));
        assert!(of(&|b| { let r = b.reg(); read(b, r, 0, "x"); store(b, 0, "x", 1); }));
        assert!(of(&|b| { store(b, 0, "x", 1); store(b, 0, "x", 1); }));
        assert!(!of(&|b| { let r = b.reg(); read(b, r, 1, "x"); read(b, r, 0, "y"); store(b, 0, "x", 1); }));
        // Another object is there now.
        assert!(!of(&|b| { read(b, 0, 0, "x"); store(b, 0, "x", 1); }));
        assert_eq!([None, Some(Kind::Num), Some(Kind::Nil), Some(Kind::Object), Some(Kind::Int), Some(Kind::Bool)].map(storable),
            [true, true, true, true, false, false]);
    }
}
