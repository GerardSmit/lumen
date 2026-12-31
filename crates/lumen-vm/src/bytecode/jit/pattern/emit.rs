//! From the form of a pattern to code.
//!
//! A part of a pattern is entered at a position and left behind the elements it took. When what follows
//! does not match there, the part is entered again, to match in another way; when there is no way left, it
//! goes where the part before it is entered again. [`Emit::part`] is told that last place, emits the part,
//! and tells where it is entered again. For a part that matches in one way at most, that is the same place,
//! and nothing is kept for it.
//!
//! What a part needs when it is entered again is in variables ([`Emit::keep`]). A round of a repeat can be
//! entered again when others came after it, so each leaves the variables of its parts on a stack.

use crate::exec::native::PTR;
use lumen_codegen::{
    AliasClass, AliasSet, BinaryOp, Block, CallEffects, ConvOp, FuncRef, Function, FunctionBuilder, IntCC, MemFlags, MemKind, Signature, Type, Value,
    Variable,
};
use lumen_common::regex::form::{Edge, Far, Form, Like, Near, Part, Set, Starts, Toward, What, MANY};
use lumen_common::regex::native::{self as run, Call, Width, STOPPED, UNSET};
use lumen_common::regex::Dialect;
use std::mem::offset_of;

/// The integers of the code: positions and addresses.
const W: Type = PTR;
const HEAD: AliasClass = AliasClass(5);
const SLOTS: AliasClass = AliasClass(6);
const STACK: AliasClass = AliasClass(7);
const INPUT: AliasClass = AliasClass(8);
const TABLES: AliasClass = AliasClass(9);

/// A word of the call that is as wide as an address.
const WORD: MemKind = crate::exec::native::PTR_MEM;
/// A position in four bytes.
const PLACE: MemKind = crate::exec::native::U32_AS_PTR;

/// Where the code gets what is not in it.
pub(super) struct Links {
    /// Added to the numbers of the helpers.
    pub helpers: u32,
    /// The symbol of the tables, for code that runs in another process. Else they are in the call, and the code can
    /// have addresses of parts of the form.
    pub tables: Option<u32>,
}

/// The helpers the code calls, by the number it knows them by.
pub(super) const GROW: u32 = 1;
const POLL: u32 = 2;
const HAS: u32 = 3;
const SAME: u32 = 4;

/// Where the helper `id` is, for elements of a width.
pub(super) fn helper(id: u32, width: Width) -> Option<u64> {
    Some(match id {
        GROW => run::grow as *const () as u64,
        POLL => run::poll as *const () as u64,
        HAS => run::has as *const () as u64,
        SAME => run::same(width) as u64,
        _ => return None,
    })
}

/// The most rounds with a test of their own at the start of a run.
const FIRST_ROUNDS: u32 = 4;
/// The most ranges of a set with a test of their own.
const MOST_RANGES: usize = 24;
/// The most words that a round leaves on the stack.
const MOST_KEPT: usize = 256;

fn bytes(width: Width) -> i64 {
    match width {
        Width::One => 1,
        Width::Two => 2,
        Width::Four => 4,
    }
}

/// Where a part is entered: `by` elements on from `pos`, in the direction the parts go.
#[derive(Clone, Copy)]
struct At {
    pos: Value,
    by: u32,
    /// So many elements are ahead at the least.
    room: u32,
    /// What the element ahead is one of, if there is one.
    ahead: Starts,
}

impl At {
    fn new(pos: Value) -> At {
        At { pos, by: 0, room: 0, ahead: Starts::ALL }
    }
}

/// What is known of all that follows a part.
#[derive(Clone, Copy)]
struct Next {
    /// Where it matches ahead of an element, that is one of these.
    starts: Starts,
    /// It takes so many elements at the least.
    least: u32,
}

impl Next {
    const END: Next = Next { starts: Starts::ALL, least: 0 };

    /// `part`, and then this.
    fn behind(self, part: &Part) -> Next {
        let starts = if part.passes { part.starts.or(self.starts) } else { part.starts };
        Next { starts, least: part.least.saturating_add(self.least) }
    }
}

/// How to tell whether an element below 256 is in a set without a table.
#[derive(Clone, Copy)]
enum Plain {
    Is(u32),
    /// With this bit set, it is that one.
    With(u32, u32),
    Between(u32, u32),
    WithBetween(u32, u32, u32),
}

fn plain(near: Near) -> Option<Plain> {
    let run = |set: Near| {
        let (lo, n) = (set.iter().next()?, set.len());
        (set.iter().last()? == lo + n - 1).then_some((lo, lo + n - 1))
    };
    if let Some((lo, hi)) = run(near) {
        return Some(if lo == hi { Plain::Is(lo) } else { Plain::Between(lo, hi) });
    }
    (0..8).map(|k| 1 << k).find_map(|bit| {
        if near.iter().any(|c| !near.has(c ^ bit)) {
            return None;
        }
        let (lo, hi) = run(Near::of(|c| near.has(c) && c & bit != 0))?;
        Some(if lo == hi { Plain::With(bit, lo) } else { Plain::WithBetween(bit, lo, hi) })
    })
}

/// What an element from 256 on is taken for by a test of those below.
#[derive(Clone, Copy, PartialEq)]
enum Beyond {
    /// There is none.
    Never,
    In,
    Out,
}

pub(super) struct Emit<'a> {
    b: FunctionBuilder<'a>,
    form: &'a Form,
    width: Width,
    call: Value,
    input: Value,
    end: Value,
    tables: Value,
    helpers: [FuncRef; 4],
    stopped: Block,
    /// The bytes of the stack in use.
    used: Variable,
    /// The variables of the parts so far that one of them needs when it is entered again.
    kept: Vec<Variable>,
    /// The parts go from the last to the first.
    back: bool,
    /// The sets that are looked up in a table, a bit of its bytes each.
    sets: Vec<Near>,
    /// Where the run ends that every match begins with.
    lead: Option<Variable>,
    /// The code has the address of a part of the form.
    bound: bool,
}

/// The function for the pattern `form` over elements of `width`, and its tables.
pub(super) fn build(form: &Form, width: Width, links: &Links) -> Result<(Function, Box<[u8]>), String> {
    let mut func = Function::new("pattern", Signature::new(vec![W], vec![Type::I64]));
    let c = |params: &[Type]| Signature::new(params.to_vec(), vec![Type::I32]);
    let head = CallEffects::writes(AliasSet::of(HEAD).with(STACK));
    let helpers = [
        func.import_function_with_effects(c(&[W]), links.helpers + GROW, head),
        func.import_function_with_effects(c(&[W]), links.helpers + POLL, head),
        func.import_function_with_effects(c(&[W, Type::I32]), links.helpers + HAS, CallEffects::READONLY),
        func.import_function_with_effects(c(&[W, W, W, W, W]), links.helpers + SAME, CallEffects::READONLY),
    ];
    let sets = Emit::whole(FunctionBuilder::new(&mut func), form, width, helpers, links.tables)?;
    let mut tables = vec![0u8; 256 * sets.len().div_ceil(8)].into_boxed_slice();
    for (k, set) in sets.iter().enumerate() {
        set.iter().for_each(|c| tables[256 * (k / 8) + c as usize] |= 1 << (k % 8));
    }
    Ok((func, tables))
}

impl Emit<'_> {
    /// The body of the function, and the sets it looks up.
    fn whole(mut b: FunctionBuilder, form: &Form, width: Width, helpers: [FuncRef; 4], tables: Option<u32>) -> Result<Vec<Near>, String> {
        let entry = b.create_entry_block();
        let call = b.block_params(entry)[0];
        let head = MemFlags::new(HEAD).notrap().readonly();
        let mut load = |offset: usize| b.load_with(WORD, call, offset as i32, head);
        let (input, end) = (load(offset_of!(Call, input)), load(offset_of!(Call, end)));
        let apart = tables.is_some();
        let tables = match tables {
            Some(symbol) => b.symbol_addr(symbol),
            None => load(offset_of!(Call, tables)),
        };
        let (stopped, used) = (b.create_block(), b.declare_var(W));
        let (kept, sets) = (Vec::new(), Vec::new());
        let mut e = Emit { b, form, width, call, input, end, tables, helpers, stopped, used, kept, back: false, sets, lead: None, bound: false };
        e.search()?;
        if apart && e.bound {
            return Err("it asks the matcher about a set".into());
        }
        e.at(stopped);
        e.b.mark_cold();
        let out = e.b.iconst(Type::I64, STOPPED as i64);
        e.b.ret(&[out]);
        e.b.finish();
        Ok(e.sets)
    }

    fn num(&mut self, n: i64) -> Value {
        self.b.iconst(W, n)
    }

    fn add(&mut self, v: Value, n: i64) -> Value {
        let n = self.num(n);
        self.b.binary(BinaryOp::Iadd, v, n)
    }

    fn head(&mut self, offset: usize) -> Value {
        self.b.load_with(WORD, self.call, offset as i32, MemFlags::new(HEAD).notrap())
    }

    fn block(&mut self) -> Block {
        self.b.create_block()
    }

    fn at(&mut self, block: Block) {
        self.b.switch_to_block(block);
    }

    /// Go on where `ok` holds, and to `miss` where not.
    fn need(&mut self, ok: Value, miss: Block) {
        let go = self.block();
        self.b.brif(ok, go, &[], miss, &[]);
        self.at(go);
    }

    fn cmp(&mut self, cc: IntCC, a: Value, b: i64) -> Value {
        let b = self.num(b);
        self.b.icmp(cc, a, b)
    }

    fn var(&mut self, v: Value) -> Variable {
        let var = self.b.declare_var(W);
        self.b.def_var(var, v);
        var
    }

    /// A variable with `v` in it that is still there when the part is entered again.
    fn keep(&mut self, v: Value) -> Variable {
        let var = self.var(v);
        self.kept.push(var);
        var
    }

    // ----- the groups ------------------------------------------------------------------------

    fn slot_flags() -> MemFlags {
        MemFlags::new(SLOTS).notrap().writeback()
    }

    fn slot(&mut self, k: u32) -> Value {
        self.b.load_with(PLACE, self.call, (offset_of!(Call, slots) + 4 * k as usize) as i32, Emit::slot_flags())
    }

    fn set_slot(&mut self, k: u32, v: Value) {
        self.b.store_with(PLACE, self.call, v, (offset_of!(Call, slots) + 4 * k as usize) as i32, Emit::slot_flags());
    }

    fn python(&self) -> bool {
        self.form.dialect == Dialect::Python
    }

    /// The slot of the group that matched last.
    fn last(&self) -> u32 {
        2 * (self.form.groups + 1)
    }

    /// The slots that something among `groups` writes.
    fn slots(&self, groups: Option<(u32, u32)>) -> Vec<u32> {
        let Some((lo, hi)) = groups else { return Vec::new() };
        let last = self.python().then(|| self.last());
        (2 * lo..2 * hi + 2).chain(last).collect()
    }

    /// Those of them that something reads before they are written again.
    fn early(&self, groups: Option<(u32, u32)>) -> Vec<u32> {
        let Some((lo, hi)) = groups else { return Vec::new() };
        self.form.early.iter().filter(|g| (lo..=hi).contains(g)).flat_map(|&g| [2 * g, 2 * g + 1]).collect()
    }

    fn unset(&mut self, slots: &[u32]) {
        let none = self.num(if W == Type::I64 { UNSET as i64 } else { -1 });
        for &k in slots {
            self.set_slot(k, none);
        }
    }

    /// What the groups in a part have to be where the part does not match: what they were, in Python. In
    /// ECMAScript they are not set then.
    fn before(&mut self, slots: &[u32]) -> Vec<Variable> {
        if !self.python() {
            self.unset(slots);
            return Vec::new();
        }
        slots.iter().map(|&k| self.slot(k)).collect::<Vec<_>>().into_iter().map(|v| self.keep(v)).collect()
    }

    fn undo(&mut self, slots: &[u32], before: &[Variable]) {
        if !self.python() {
            return self.unset(slots);
        }
        for (&k, &old) in slots.iter().zip(before) {
            let v = self.b.use_var(old);
            self.set_slot(k, v);
        }
    }

    // ----- the stack and the work done -------------------------------------------------------

    /// The helper `k` goes on unless it says no.
    fn ask(&mut self, k: usize, go: Block) {
        self.b.mark_cold();
        let ok = self.b.call_fn(self.helpers[k], &[self.call])[0];
        self.b.brif(ok, go, &[], self.stopped, &[]);
    }

    fn push(&mut self, values: &[Value]) {
        if values.is_empty() {
            return;
        }
        let used = self.b.use_var(self.used);
        let after = self.add(used, 4 * values.len() as i64);
        let room = self.head(offset_of!(Call, room));
        let (go, more) = (self.block(), self.block());
        let fits = self.b.icmp(IntCC::Ule, after, room);
        self.b.brif(fits, go, &[], more, &[]);
        self.at(more);
        self.ask(0, go);
        self.at(go);
        let base = self.head(offset_of!(Call, stack));
        let to = self.b.binary(BinaryOp::Iadd, base, used);
        for (k, &v) in values.iter().enumerate() {
            self.b.store_with(PLACE, to, v, 4 * k as i32, MemFlags::new(STACK));
        }
        self.b.def_var(self.used, after);
    }

    fn pop(&mut self, count: usize) -> Vec<Value> {
        if count == 0 {
            return Vec::new();
        }
        let used = self.b.use_var(self.used);
        let before = self.add(used, -4 * count as i64);
        self.b.def_var(self.used, before);
        let base = self.head(offset_of!(Call, stack));
        let from = self.b.binary(BinaryOp::Iadd, base, before);
        (0..count).map(|k| self.b.load_with(PLACE, from, 4 * k as i32, MemFlags::new(STACK))).collect()
    }

    /// So much work was done.
    fn worked(&mut self, work: Value) {
        let fuel = self.head(offset_of!(Call, fuel));
        let left = self.b.binary(BinaryOp::Isub, fuel, work);
        self.b.store_with(WORD, self.call, left, offset_of!(Call, fuel) as i32, MemFlags::new(HEAD).notrap());
        let (go, ask) = (self.block(), self.block());
        let some = self.cmp(IntCC::Sge, left, 0);
        self.b.brif(some, go, &[], ask, &[]);
        self.at(ask);
        self.ask(1, go);
        self.at(go);
    }

    fn step(&mut self) {
        let one = self.num(1);
        self.worked(one);
    }

    // ----- elements --------------------------------------------------------------------------

    /// The position that `at` is.
    fn place(&mut self, at: At) -> Value {
        match (at.by, self.back) {
            (0, _) => at.pos,
            (by, false) => self.add(at.pos, by as i64),
            (by, true) => self.add(at.pos, -(by as i64)),
        }
    }

    /// Check that there are elements ahead, for all that is sure to be taken: `need`.
    fn room(&mut self, at: At, need: u32, miss: Block) -> At {
        if at.room != 0 {
            return at;
        }
        let there = if self.back { at.pos } else { self.b.binary(BinaryOp::Isub, self.end, at.pos) };
        let want = at.by as i64 + need as i64;
        let ok = self.cmp(IntCC::Uge, there, want);
        self.need(ok, miss);
        At { room: need, ..at }
    }

    /// The element `ahead` elements on from `at` (-1: the one before it), which there is.
    fn element(&mut self, at: At, ahead: i64) -> Value {
        let size = bytes(self.width);
        let kind = match (self.width, W) {
            (Width::One, Type::I64) => MemKind::I64U8,
            (Width::One, _) => MemKind::I32U8,
            (Width::Two, Type::I64) => MemKind::I64U16,
            (Width::Two, _) => MemKind::I32U16,
            (Width::Four, _) => PLACE,
        };
        let off = if self.back { -(at.by as i64 + ahead) - 1 } else { at.by as i64 + ahead };
        let (pos, off) = if off.abs() < 1 << 24 { (at.pos, off) } else { (self.add(at.pos, off), 0) };
        let addr = self.b.scaled_addr(self.input, pos, size);
        self.b.load_with(kind, addr, (off * size) as i32, MemFlags::new(INPUT).readonly().loose())
    }

    fn holds(&mut self, plain: Plain, c: Value) -> Value {
        let between = |e: &mut Self, c, lo: u32, hi: u32| {
            let from = e.add(c, -(lo as i64));
            e.cmp(IntCC::Ule, from, (hi - lo) as i64)
        };
        match plain {
            Plain::Is(k) => self.cmp(IntCC::Eq, c, k as i64),
            Plain::Between(lo, hi) => between(self, c, lo, hi),
            Plain::With(bit, k) => {
                let bit = self.num(bit as i64);
                let c = self.b.binary(BinaryOp::Bor, c, bit);
                self.cmp(IntCC::Eq, c, k as i64)
            }
            Plain::WithBetween(bit, lo, hi) => {
                let bit = self.num(bit as i64);
                let c = self.b.binary(BinaryOp::Bor, c, bit);
                between(self, c, lo, hi)
            }
        }
    }

    /// The bit of `c`, below 256, in the table of `near`: not 0 if it is in there.
    fn look_up(&mut self, near: Near, c: Value) -> Value {
        let k = self.sets.iter().position(|s| *s == near).unwrap_or_else(|| {
            self.sets.push(near);
            self.sets.len() - 1
        });
        let addr = self.b.binary(BinaryOp::Iadd, self.tables, c);
        let byte = self.b.load_with(MemKind::I32U8, addr, 256 * (k / 8) as i32, MemFlags::new(TABLES).readonly());
        let bit = self.b.iconst(Type::I32, 1 << (k % 8));
        self.b.binary(BinaryOp::Band, byte, bit)
    }

    /// Go to `hit` if `c` is in `near`, else to `miss`.
    fn test_near(&mut self, near: Near, beyond: Beyond, c: Value, hit: Block, miss: Block) {
        if near.is_empty() && beyond != Beyond::In {
            return self.b.jump(miss, &[]);
        }
        if near == Near::ALL && beyond != Beyond::Out {
            return self.b.jump(hit, &[]);
        }
        if let Some(p) = plain(near).filter(|_| beyond != Beyond::In) {
            let ok = self.holds(p, c);
            return self.b.brif(ok, hit, &[], miss, &[]);
        }
        if let Some(p) = plain(near.others()).filter(|_| beyond != Beyond::Out) {
            let ok = self.holds(p, c);
            return self.b.brif(ok, miss, &[], hit, &[]);
        }
        if beyond != Beyond::Never {
            let (below, there) = (self.block(), self.cmp(IntCC::Ult, c, 256));
            self.b.brif(there, below, &[], if beyond == Beyond::In { hit } else { miss }, &[]);
            self.at(below);
        }
        let bit = self.look_up(near, c);
        self.b.brif(bit, hit, &[], miss, &[]);
    }

    /// Go to `hit` where `c` is in one of `ranges`, which are in order, and to `miss` where not.
    fn test_ranges(&mut self, ranges: &[(u32, u32)], c: Value, hit: Block, miss: Block) {
        if ranges.len() > 4 {
            let (first, rest) = ranges.split_at(ranges.len() / 2);
            let (low, high, before) = (self.block(), self.block(), self.cmp(IntCC::Ult, c, rest[0].0 as i64));
            self.b.brif(before, low, &[], high, &[]);
            for (part, block) in [(first, low), (rest, high)] {
                self.at(block);
                self.test_ranges(part, c, hit, miss);
            }
            return;
        }
        for (k, &(lo, hi)) in ranges.iter().enumerate() {
            let p = if lo == hi { Plain::Is(lo) } else { Plain::Between(lo, hi) };
            let ok = if hi == u32::MAX { self.cmp(IntCC::Uge, c, lo as i64) } else { self.holds(p, c) };
            let other = if k + 1 == ranges.len() { miss } else { self.block() };
            self.b.brif(ok, hit, &[], other, &[]);
            if other != miss {
                self.at(other);
            }
        }
    }

    /// Go on where `c` is in `set`, and to `miss` where not.
    fn test(&mut self, set: &Set, c: Value, miss: Block) {
        let hit = self.block();
        match &set.far {
            _ if self.width == Width::One => self.test_near(set.near, Beyond::Never, c, hit, miss),
            Far::None => self.test_near(set.near, Beyond::Out, c, hit, miss),
            Far::All => self.test_near(set.near, Beyond::In, c, hit, miss),
            far => {
                let (below, above) = (self.block(), self.block());
                let there = self.cmp(IntCC::Ult, c, 256);
                self.b.brif(there, below, &[], above, &[]);
                self.at(below);
                self.test_near(set.near, Beyond::Never, c, hit, miss);
                self.at(above);
                match far {
                    Far::Ranges(ranges) if ranges.len() <= MOST_RANGES => self.test_ranges(ranges, c, hit, miss),
                    _ => {
                        self.bound = true;
                        let set = self.num(std::ptr::from_ref(set) as i64);
                        let c = if W == Type::I64 { self.b.convert(ConvOp::Wrap, Type::I32, c) } else { c };
                        let ok = self.b.call_fn(self.helpers[2], &[set, c])[0];
                        self.b.brif(ok, hit, &[], miss, &[]);
                    }
                }
            }
        }
        self.at(hit);
    }

    /// One element of `set`.
    fn one(&mut self, set: &Set, at: At, next: &Next, miss: Block) -> At {
        let at = self.room(at, next.least.saturating_add(1), miss);
        if !at.ahead.within(set) {
            let c = self.element(at, 0);
            self.test(set, c, miss);
        }
        At { by: at.by + 1, room: at.room - 1, ahead: Starts::ALL, ..at }
    }

    // ----- parts -----------------------------------------------------------------------------

    /// Where every match goes.
    fn search(&mut self) -> Result<(), String> {
        let root = &self.form.root;
        let start = self.head(offset_of!(Call, start));
        let last = self.head(offset_of!(Call, last));
        // The last position with as many elements behind it as every match takes.
        let far = self.add(self.end, -(root.least as i64));
        let nearer = self.b.icmp(IntCC::Slt, far, last);
        let last = self.b.select(nearer, far, last);
        let none = self.block();
        let from = self.var(start);
        let zero = self.num(0);
        self.b.def_var(self.used, zero);
        if root.anchored {
            let ok = self.cmp(IntCC::Eq, start, 0);
            self.need(ok, none);
        }
        let (attempt, again) = (self.block(), self.block());
        self.b.jump(attempt, &[]);

        self.at(attempt);
        let s = self.b.use_var(from);
        let ok = self.b.icmp(IntCC::Sle, s, last);
        self.need(ok, none);
        let starts = if root.passes { Starts::ALL } else { root.starts };
        let mut at = At { room: root.least, ..At::new(s) };
        if root.least != 0 && Self::tells(starts) && !root.anchored {
            let c = self.element(at, 0);
            let (hit, miss) = (self.block(), self.block());
            self.test_near(starts.near, self.beyond(starts), c, hit, miss);
            self.at(miss);
            let on = self.add(s, 1);
            self.b.def_var(from, on);
            self.b.jump(attempt, &[]);
            self.at(hit);
            at.ahead = Starts { far: starts.far && self.width != Width::One, ..starts };
        }
        let lead = self.lead_of(root).then(|| self.var(s));
        self.lead = lead;
        self.b.def_var(self.used, zero);
        let (at, more) = self.part(root, at, &Next::END, again)?;
        let to = self.place(at);
        if self.python() {
            let least = self.head(offset_of!(Call, least_end));
            let ok = self.b.icmp(IntCC::Uge, to, least);
            self.need(ok, more);
            let not = self.head(offset_of!(Call, not_at));
            let ok = self.b.icmp(IntCC::Ne, to, not);
            self.need(ok, more);
        }
        self.set_slot(0, s);
        self.set_slot(1, to);
        let yes = self.b.iconst(Type::I64, 1);
        self.b.ret(&[yes]);

        self.at(again);
        let mut on = self.add(s, 1);
        if let Some(lead) = lead {
            // Whatever follows was tried behind each element of the run.
            let end = self.b.use_var(lead);
            let more = self.b.icmp(IntCC::Ugt, end, on);
            on = self.b.select(more, end, on);
        }
        self.b.def_var(from, on);
        if root.anchored {
            self.b.jump(none, &[]);
        } else {
            self.b.jump(attempt, &[]);
        }
        self.at(none);
        let no = self.b.iconst(Type::I64, 0);
        self.b.ret(&[no]);
        Ok(())
    }

    /// Whether every match begins with as many elements of a set as there are, outside of a group.
    fn lead_of(&self, root: &Part) -> bool {
        match &root.what {
            What::Repeat { body, max: MANY, greedy: true, .. } => matches!(body.what, What::One(_)),
            What::Seq(parts) => self.lead_of(&parts[0]),
            _ => false,
        }
    }

    fn part(&mut self, p: &Part, at: At, next: &Next, fail: Block) -> Result<(At, Block), String> {
        Ok(match &p.what {
            What::Empty => (at, fail),
            What::One(set) => (self.one(set, at, next, fail), fail),
            What::Seq(parts) => {
                let mut nexts = vec![*next; parts.len()];
                for k in (1..parts.len()).rev() {
                    nexts[k - 1] = nexts[k].behind(&parts[k]);
                }
                let (mut at, mut fail) = (at, fail);
                for (p, next) in parts.iter().zip(&nexts) {
                    (at, fail) = self.part(p, at, next, fail)?;
                }
                (at, fail)
            }
            What::Either(parts) => self.either(p, parts, at, next, fail)?,
            What::Group(g, body) => {
                let early = self.early(Some((*g, *g)));
                let before = if early.is_empty() { Vec::new() } else { self.before(&early) };
                let fail = if early.is_empty() { fail } else { self.block_that(|e| e.undo(&early, &before), fail) };
                let from = self.place(at);
                self.set_slot(2 * g + u32::from(self.back), from);
                let (at, mut again) = self.part(body, at, next, fail)?;
                let (to, end) = (self.place(at), 2 * g + u32::from(!self.back));
                self.set_slot(end, to);
                if !early.is_empty() && again != fail {
                    // The body goes on, and may read where it ended before.
                    let was = before.get(end as usize % 2).copied();
                    again = self.block_that(|e| e.undo(&[end], was.as_slice()), again);
                }
                if self.python() {
                    let g = self.num(*g as i64);
                    self.set_slot(self.last(), g);
                }
                (at, again)
            }
            What::Repeat { body, min, max, greedy } => match &body.what {
                What::One(set) => self.run(set, (*min, *max, *greedy), at, next, fail),
                _ => self.repeat(body, (*min, *max, *greedy), at, next, fail)?,
            },
            What::Edge(edge) => (self.edge(edge, at, fail), fail),
            What::Same(groups, like) => (self.same(groups, like, at, fail), fail),
            What::Look { not, toward, body } => self.look(p, *not, *toward, body, at, fail)?,
            What::Atomic(body) => {
                let again = self.left(p, fail);
                let (kept, used) = (self.kept.len(), self.b.use_var(self.used));
                let (at, _) = self.part(body, at, &Next::END, fail)?;
                // The other ways are never tried.
                self.b.def_var(self.used, used);
                self.kept.truncate(kept);
                (at, again)
            }
            What::Given(g, both) => {
                let slots = self.slots(p.groups);
                let before = if slots.is_empty() { Vec::new() } else { self.before(&slots) };
                let (yes, no) = (self.block(), self.block());
                let end = self.slot(2 * g + 1);
                let set = self.cmp(IntCC::Ne, end, UNSET as i64);
                self.b.brif(set, yes, &[], no, &[]);
                let fail = if slots.is_empty() { fail } else { self.block_that(|e| e.undo(&slots, &before), fail) };
                let ways = both.iter().zip([yes, no]).map(|(part, begin)| Way { part, begin, miss: fail, done: fail }).collect();
                self.join(ways, at, None, next)?
            }
        })
    }

    /// A block that does `what` and goes to `to`, for another to go to.
    fn block_that(&mut self, what: impl FnOnce(&mut Self), to: Block) -> Block {
        let (here, block) = (self.b.current_block().expect("in a block"), self.block());
        self.at(block);
        what(self);
        self.b.jump(to, &[]);
        self.at(here);
        block
    }

    /// Where a part goes that is not entered again once it matched: to `fail`, its groups being what they
    /// are now. In ECMAScript that matters only for those that are read before they are written again.
    fn left(&mut self, p: &Part, fail: Block) -> Block {
        let slots = if self.python() { self.slots(p.groups) } else { self.early(p.groups) };
        if slots.is_empty() {
            return fail;
        }
        let before = if self.python() { self.before(&slots) } else { Vec::new() };
        self.block_that(|e| e.undo(&slots, &before), fail)
    }

    /// Whether elements of `a` and of `b` are never the same.
    fn apart(&self, a: Starts, b: Starts) -> bool {
        a.near.and(b.near).is_empty() && (self.width == Width::One || !(a.far && b.far))
    }

    /// Whether it is worth looking at an element for whether it is one of `starts`.
    fn tells(starts: Starts) -> bool {
        starts.near.len() < 200
    }

    /// Whether none of `parts` from the one behind `k` on matches where that one did.
    fn settled(&self, parts: &[Part], k: usize, next: &Next) -> bool {
        let p = &parts[k];
        p.least != 0 && !p.passes && parts[k + 1..].iter().all(|q| self.apart(p.starts, next.behind(q).starts))
    }

    /// Whether `p` ahead of `next` matches in one way at most, so that nothing of it is kept.
    fn one_way(&self, p: &Part, next: &Next) -> bool {
        if !self.early(p.groups).is_empty() {
            return false;
        }
        match &p.what {
            What::Seq(parts) => {
                let mut next = *next;
                parts.iter().rev().all(|p| {
                    let one = self.one_way(p, &next);
                    next = next.behind(p);
                    one
                })
            }
            What::Either(parts) => {
                let free = !self.python() || p.groups.is_none();
                free && (0..parts.len()).all(|k| self.one_way(&parts[k], next) && self.settled(parts, k, next))
            }
            What::Group(_, body) => self.one_way(body, next),
            What::Repeat { body, min, max, .. } => match &body.what {
                What::One(set) => min == max || self.apart(set.starts(), next.starts),
                _ => self.ends_once(body, next) && self.one_way(body, &self.round(body, next)),
            },
            What::Given(..) => false,
            What::Atomic(_) | What::Look { not: false, .. } => !self.python() || p.groups.is_none(),
            _ => true,
        }
    }

    /// What follows a round of `body`: another one, or `next`.
    fn round(&self, body: &Part, next: &Next) -> Next {
        Next { starts: body.starts.or(next.starts), least: next.least }
    }

    /// Whether `next` never matches where a round of `body` did, so that no round is taken back.
    fn ends_once(&self, body: &Part, next: &Next) -> bool {
        let free = !self.python() || body.groups.is_none();
        free && body.least != 0 && !body.passes && self.apart(body.starts, next.starts)
    }

    fn either(&mut self, p: &Part, parts: &[Part], at: At, next: &Next, fail: Block) -> Result<(At, Block), String> {
        let (slots, kept) = (self.slots(p.groups), self.kept.len());
        let before = if slots.is_empty() { Vec::new() } else { self.before(&slots) };
        let from = self.keep(at.pos);
        let begins: Vec<Block> = parts.iter().map(|_| self.block()).collect();
        self.b.jump(begins[0], &[]);
        let mut ways = Vec::with_capacity(parts.len());
        let last = if self.python() && !slots.is_empty() { self.block_that(|e| e.undo(&slots, &before), fail) } else { fail };
        for (k, part) in parts.iter().enumerate() {
            let miss = match begins.get(k + 1) {
                None => last,
                Some(&other) => {
                    let slots = if self.python() { slots.clone() } else { self.slots(part.groups) };
                    if slots.is_empty() { other } else { self.block_that(|e| e.undo(&slots, &before), other) }
                }
            };
            let done = if self.settled(parts, k, next) { last } else { miss };
            ways.push(Way { part, begin: begins[k], miss, done });
        }
        let (to, again) = self.join(ways, at, Some(from), next)?;
        if again == fail {
            self.kept.truncate(kept);
        }
        Ok((to, again))
    }

    /// Each of `ways` begins at `at`, whose position is in `from` if there may be more than one, and all
    /// go on together.
    fn join(&mut self, ways: Vec<Way>, at: At, from: Option<Variable>, next: &Next) -> Result<(At, Block), String> {
        let all = self.block();
        let zero = self.num(0);
        let (which, to) = (self.keep(zero), self.var(zero));
        let mut again = Vec::with_capacity(ways.len());
        for (k, way) in ways.into_iter().enumerate() {
            self.at(way.begin);
            let at = At { pos: from.map_or(at.pos, |v| self.b.use_var(v)), ..at };
            let (at, more) = self.part(way.part, at, next, way.miss)?;
            again.push(if more == way.miss { way.done } else { more });
            let (k, pos) = (self.num(k as i64), self.place(at));
            self.b.def_var(which, k);
            self.b.def_var(to, pos);
            self.b.jump(all, &[]);
        }
        let mut more = again[0];
        if again.iter().any(|b| *b != more) {
            more = self.block();
            self.at(more);
            self.step();
            let which = self.b.use_var(which);
            if let [first, second] = again[..] {
                let which = self.cmp(IntCC::Ne, which, 0);
                self.b.brif(which, second, &[], first, &[]);
            } else {
                let targets: Vec<_> = again[1..].iter().map(|&b| (b, Vec::new())).collect();
                let k = self.add(which, -1);
                let k = if W == Type::I64 { self.b.convert(ConvOp::Wrap, Type::I32, k) } else { k };
                self.b.br_table(k, &targets, (again[0], &[]));
            }
        }
        self.at(all);
        Ok((At::new(self.b.use_var(to)), more))
    }

    /// The position `n` elements on from `pos`.
    fn on(&mut self, pos: Value, n: i64) -> Value {
        self.add(pos, if self.back { -n } else { n })
    }

    /// How far a run from `lo` goes at the most.
    fn stop(&mut self, lo: Value, max: u32) -> Value {
        if self.back {
            let zero = self.num(0);
            if max == MANY {
                return zero;
            }
            let least = self.add(lo, -(max as i64));
            let over = self.b.icmp(IntCC::Slt, least, zero);
            return self.b.select(over, zero, least);
        }
        if max == MANY {
            return self.end;
        }
        let left = self.b.binary(BinaryOp::Isub, self.end, lo);
        let (most, far) = (self.cmp(IntCC::Ule, left, max as i64), self.add(lo, max as i64));
        self.b.select(most, self.end, far)
    }

    /// Whether there is an element ahead of `pos` before `stop`.
    fn ahead_of(&mut self, pos: Value, stop: Value) -> Value {
        self.b.icmp(if self.back { IntCC::Sgt } else { IntCC::Slt }, pos, stop)
    }

    /// Elements of `set`, as many as there are or as few as it takes.
    fn run(&mut self, set: &Set, (min, max, greedy): (u32, u32, bool), at: At, next: &Next, fail: Block) -> (At, Block) {
        let mut at = at;
        let first = if min <= FIRST_ROUNDS { min } else { 0 };
        for k in 1..=first {
            let next = Next { least: next.least.saturating_add(first - k), ..*next };
            at = self.one(set, at, &next, fail);
        }
        let (min, max) = (min - first, if max == MANY { MANY } else { max - first });
        if max == 0 {
            return (at, fail);
        }
        let once = min == max || self.apart(set.starts(), next.starts);
        if !greedy && !once {
            if min != 0 {
                (at, _) = self.run(set, (min, min, true), at, next, fail);
            }
            return self.short_run(set, if max == MANY { MANY } else { max - min }, at, next, fail);
        }
        let lo = self.place(at);
        let stop = self.stop(lo, if max == 1 { MANY } else { max });
        let to = self.var(lo);
        let (head, more, out) = (self.block(), self.block(), self.block());
        self.b.jump(head, &[]);
        self.at(head);
        let pos = self.b.use_var(to);
        let there = self.ahead_of(pos, stop);
        self.b.brif(there, more, &[], out, &[]);
        self.at(more);
        let c = self.element(At::new(pos), 0);
        self.test(set, c, out);
        let on = self.on(pos, 1);
        self.b.def_var(to, on);
        self.b.jump(if max == 1 { out } else { head }, &[]);
        self.at(out);
        let hi = self.b.use_var(to);
        if let Some(lead) = self.lead.take() {
            self.b.def_var(lead, hi);
        }
        let len = if self.back { self.b.binary(BinaryOp::Isub, lo, hi) } else { self.b.binary(BinaryOp::Isub, hi, lo) };
        if min != 0 {
            let enough = self.cmp(IntCC::Uge, len, min as i64);
            self.need(enough, fail);
        }
        if max > 64 {
            // A short run is no work to speak of.
            let (long, go) = (self.block(), self.block());
            let some = self.cmp(IntCC::Ugt, len, 64);
            self.b.brif(some, long, &[], go, &[]);
            self.at(long);
            self.b.mark_cold();
            self.worked(len);
            self.b.jump(go, &[]);
            self.at(go);
        }
        let mut at = At::new(hi);
        if once {
            if max == MANY {
                at.ahead = Starts { near: set.near.others(), far: !matches!(set.far, Far::All) };
            }
            return (at, fail);
        }
        let least = self.on(lo, min as i64);
        let (least, cur) = (self.keep(least), self.keep(hi));
        let (go, again, less) = (self.block(), self.block(), self.block());
        self.b.jump(go, &[]);
        self.at(again);
        self.step();
        self.b.jump(less, &[]);
        self.at(less);
        let (pos, least) = (self.b.use_var(cur), self.b.use_var(least));
        let some = self.b.icmp(IntCC::Ne, pos, least);
        self.need(some, fail);
        let pos = self.on(pos, -1);
        self.b.def_var(cur, pos);
        if Self::tells(next.starts) {
            let c = self.element(At::new(pos), 0);
            self.test_near(next.starts.near, self.beyond(next.starts), c, go, less);
        } else {
            self.b.jump(go, &[]);
        }
        self.at(go);
        (At::new(self.b.use_var(cur)), again)
    }

    fn beyond(&self, starts: Starts) -> Beyond {
        match self.width {
            Width::One => Beyond::Never,
            _ if starts.far => Beyond::In,
            _ => Beyond::Out,
        }
    }

    /// None of `set` at first, and one more each time it is entered again.
    fn short_run(&mut self, set: &Set, max: u32, at: At, next: &Next, fail: Block) -> (At, Block) {
        let lo = self.place(at);
        let stop = self.stop(lo, max);
        let cur = self.keep(lo);
        let stop = if max == MANY { None } else { Some(self.keep(stop)) };
        let (go, again, more) = (self.block(), self.block(), self.block());
        self.b.jump(go, &[]);
        self.at(again);
        self.step();
        self.b.jump(more, &[]);
        self.at(more);
        let pos = self.b.use_var(cur);
        let stop = match stop {
            Some(stop) => self.b.use_var(stop),
            None => self.stop(pos, MANY),
        };
        let there = self.ahead_of(pos, stop);
        self.need(there, fail);
        let c = self.element(At::new(pos), 0);
        self.test(set, c, fail);
        let pos = self.on(pos, 1);
        self.b.def_var(cur, pos);
        if Self::tells(next.starts) {
            let stop = self.stop(pos, MANY);
            let there = self.ahead_of(pos, stop);
            self.need(there, if next.least == 0 { go } else { fail });
            let c = self.element(At::new(pos), 0);
            self.test_near(next.starts.near, self.beyond(next.starts), c, go, more);
        } else {
            self.b.jump(go, &[]);
        }
        self.at(go);
        (At::new(self.b.use_var(cur)), again)
    }

    fn repeat(&mut self, body: &Part, (min, max, greedy): (u32, u32, bool), at: At, next: &Next, fail: Block) -> Result<(At, Block), String> {
        let slots = self.slots(body.groups);
        let js = !self.python();
        if js {
            self.unset(&slots);
        }
        let inner = self.round(body, next);
        let one_way = self.one_way(body, &inner);
        // No round is taken back,
        let ends = one_way && self.ends_once(body, next);
        // or it is by going so many elements back,
        let same = one_way && slots.is_empty() && body.least != 0 && body.least == body.most;
        // or by what each left on the stack: where it began and the groups before it.
        let plain = ends || same || !greedy && one_way && (js || slots.is_empty());
        let begin = if greedy && !plain { 1 } else { 0 };
        if slots.len() > MOST_KEPT {
            return Err("too many groups in a repeat".into());
        }

        let kept = self.kept.len();
        let (pos, zero) = (self.place(at), self.num(0));
        let (to, count) = (self.keep(pos), self.keep(zero));
        // Whether the round before took nothing and so was the last: only its other ways are left then.
        let done = (!js && !greedy && body.least == 0).then(|| self.keep(zero));
        let (head, round, miss, out) = (self.block(), self.block(), self.block(), self.block());
        // Where the round before is entered again.
        let back = self.block();
        self.b.jump(head, &[]);

        self.at(head);
        let n = self.b.use_var(count);
        if greedy && max != MANY {
            let full = self.cmp(IntCC::Uge, n, max as i64);
            self.b.brif(full, out, &[], round, &[]);
        } else if !greedy && min != 0 {
            let few = self.cmp(IntCC::Ult, n, min as i64);
            self.b.brif(few, round, &[], out, &[]);
        } else {
            self.b.jump(if greedy { round } else { out }, &[]);
        }

        self.at(round);
        let from = self.b.use_var(to);
        if !greedy && max != MANY {
            let n = self.b.use_var(count);
            let more = self.cmp(IntCC::Ult, n, max as i64);
            self.need(more, back);
        }
        let mut before = Vec::new();
        if !plain {
            let mut left = if greedy { vec![from] } else { Vec::new() };
            left.extend(slots.iter().map(|&k| self.slot(k)).collect::<Vec<_>>());
            self.push(&left);
        } else if greedy {
            before = slots.iter().map(|&k| self.slot(k)).collect();
        }
        if js {
            let early = self.early(body.groups);
            self.unset(&early);
        }
        let inside = self.kept.len();
        let start = (body.least == 0).then(|| self.keep(from));
        let (at, again) = self.part(body, At::new(from), &inner, miss)?;
        if one_way && again != miss {
            return Err("a round is entered again, against what was told".into());
        }
        let pos = self.place(at);
        let mut none = None;
        if let Some(start) = start {
            // A round that is not needed and takes nothing does not count in ECMAScript, and is the last in Python.
            let start = self.b.use_var(start);
            let mut some = self.b.icmp(IntCC::Ne, pos, start);
            if min != 0 {
                let n = self.b.use_var(count);
                let needed = self.cmp(IntCC::Ult, n, min as i64);
                some = self.b.binary(BinaryOp::Bor, some, needed);
            }
            if js {
                self.need(some, again);
            } else {
                none = Some(some);
            }
        }
        let vars: Vec<Variable> = if one_way { Vec::new() } else { self.kept[inside..].to_vec() };
        if vars.len() > MOST_KEPT {
            return Err("too much to keep for a round".into());
        }
        let left: Vec<Value> = vars.iter().map(|&v| self.b.use_var(v)).collect();
        self.push(&left);
        self.kept.truncate(inside);
        let n = self.b.use_var(count);
        let n = self.add(n, 1);
        self.b.def_var(count, n);
        self.b.def_var(to, pos);
        match none {
            Some(some) => {
                if let Some(done) = done {
                    let (one, zero) = (self.num(1), self.num(0));
                    let none = self.b.select(some, zero, one);
                    self.b.def_var(done, none);
                }
                self.b.brif(some, head, &[], out, &[])
            }
            None => self.b.jump(head, &[]),
        }

        // The round does not match: the one before was the last, if there are enough.
        self.at(miss);
        if !plain {
            let mut left = self.pop(begin + slots.len());
            if greedy {
                let from = left.remove(0);
                self.b.def_var(to, from);
            }
            for (&k, v) in slots.iter().zip(left) {
                self.set_slot(k, v);
            }
        }
        for (&k, v) in slots.iter().zip(before) {
            self.set_slot(k, v);
        }
        if !greedy {
            self.b.jump(back, &[]);
        } else if min != 0 {
            let n = self.b.use_var(count);
            let enough = self.cmp(IntCC::Uge, n, min as i64);
            self.b.brif(enough, out, &[], back, &[]);
        } else {
            self.b.jump(out, &[]);
        }

        self.at(back);
        if ends || !greedy && plain {
            self.b.jump(fail, &[]);
        } else {
            self.step();
            let n = self.b.use_var(count);
            let some = self.cmp(IntCC::Ne, n, 0);
            self.need(some, fail);
            let n = self.add(n, -1);
            self.b.def_var(count, n);
            let left = self.pop(vars.len());
            for (&v, x) in vars.iter().zip(left) {
                self.b.def_var(v, x);
            }
            if same {
                let to_now = self.b.use_var(to);
                let from = self.on(to_now, -(body.least as i64));
                self.b.def_var(to, from);
            }
            self.b.jump(again, &[]);
        }

        let more = if greedy { back } else { self.block() };
        if !greedy {
            self.at(more);
            self.step();
            match done {
                Some(done) => {
                    let done = self.b.use_var(done);
                    let done = self.cmp(IntCC::Ne, done, 0);
                    self.b.brif(done, back, &[], round, &[]);
                }
                None => self.b.jump(round, &[]),
            }
        }
        let more = if greedy && ends {
            self.kept.truncate(kept);
            fail
        } else {
            more
        };
        self.at(out);
        let to = self.b.use_var(to);
        Ok((At::new(to), more))
    }

    /// A place that takes nothing.
    fn edge(&mut self, edge: &Edge, at: At, fail: Block) -> At {
        let pos = self.place(at);
        let (ahead, behind) = if self.back { (-1, 0) } else { (0, -1) };
        match edge {
            Edge::Start => {
                let ok = self.cmp(IntCC::Eq, pos, 0);
                self.need(ok, fail);
            }
            Edge::End => {
                let ok = self.b.icmp(IntCC::Eq, pos, self.end);
                self.need(ok, fail);
            }
            Edge::StartOf(set) | Edge::EndOf(set) => {
                let start = matches!(edge, Edge::StartOf(_));
                let zero = self.num(0);
                let edge = if start { zero } else { self.end };
                let (go, look) = (self.block(), self.block());
                let ok = self.b.icmp(IntCC::Eq, pos, edge);
                self.b.brif(ok, go, &[], look, &[]);
                self.at(look);
                let c = self.element(at, if start { behind } else { ahead });
                self.test(set, c, fail);
                self.b.jump(go, &[]);
                self.at(go);
            }
            Edge::EndBut(k) => {
                let (go, look) = (self.block(), self.block());
                let ok = self.b.icmp(IntCC::Eq, pos, self.end);
                self.b.brif(ok, go, &[], look, &[]);
                self.at(look);
                let on = self.add(pos, 1);
                let last = self.b.icmp(IntCC::Eq, on, self.end);
                self.need(last, fail);
                let c = self.element(at, ahead);
                let ok = self.cmp(IntCC::Eq, c, *k as i64);
                self.need(ok, fail);
                self.b.jump(go, &[]);
                self.at(go);
            }
            Edge::Word(want, set) => {
                let zero = self.num(0);
                let end = self.end;
                let before = self.member(set, at, behind, pos, zero);
                let after = self.member(set, at, ahead, pos, end);
                let cc = if *want { IntCC::Ne } else { IntCC::Eq };
                let ok = self.b.icmp(cc, before, after);
                self.need(ok, fail);
            }
        }
        at
    }

    /// Whether there is an element at `which` from `at` that `set` has: 1, else 0. There is none where
    /// `pos` is `edge`.
    fn member(&mut self, set: &Set, at: At, which: i64, pos: Value, edge: Value) -> Value {
        let (all, look, out) = (self.block(), self.block(), self.block());
        let is = self.b.append_block_param(all, Type::I32);
        let there = self.b.icmp(IntCC::Ne, pos, edge);
        self.b.brif(there, look, &[], out, &[]);
        self.at(look);
        let c = self.element(at, which);
        self.test(set, c, out);
        let yes = self.b.iconst(Type::I32, 1);
        self.b.jump(all, &[yes]);
        self.at(out);
        let no = self.b.iconst(Type::I32, 0);
        self.b.jump(all, &[no]);
        self.at(all);
        is
    }

    /// What the first of `groups` that is set matched, once more.
    fn same(&mut self, groups: &[u32], like: &Like, at: At, fail: Block) -> At {
        let pos = self.place(at);
        let (to, all) = (self.var(pos), self.block());
        for &g in groups {
            let other = self.block();
            let (from, end) = (self.slot(2 * g), self.slot(2 * g + 1));
            let some = self.cmp(IntCC::Ne, from, UNSET as i64);
            self.need(some, other);
            let some = self.cmp(IntCC::Ne, end, UNSET as i64);
            self.need(some, other);
            let len = self.b.binary(BinaryOp::Isub, end, from);
            let left = if self.back { pos } else { self.b.binary(BinaryOp::Isub, self.end, pos) };
            let fits = self.b.icmp(IntCC::Ule, len, left);
            self.need(fits, fail);
            let on = self.b.binary(if self.back { BinaryOp::Isub } else { BinaryOp::Iadd }, pos, len);
            let first = if self.back { on } else { pos };
            if *like == Like::Same {
                self.equal(from, first, len, fail);
            } else {
                self.bound = true;
                let like = self.num(std::ptr::from_ref(like) as i64);
                let ok = self.b.call_fn(self.helpers[3], &[self.call, like, from, first, len])[0];
                self.need(ok, fail);
            }
            self.b.def_var(to, on);
            self.b.jump(all, &[]);
            self.at(other);
        }
        // A group that is not set matches nothing in ECMAScript, and does not match in Python.
        if self.python() {
            self.b.jump(fail, &[]);
        } else {
            self.b.jump(all, &[]);
        }
        self.at(all);
        At::new(self.b.use_var(to))
    }

    /// The elements from `a` are those from `b`, `len` of them.
    fn equal(&mut self, a: Value, b: Value, len: Value, fail: Block) {
        let zero = self.num(0);
        let k = self.var(zero);
        let (head, more, done) = (self.block(), self.block(), self.block());
        self.b.jump(head, &[]);
        self.at(head);
        let n = self.b.use_var(k);
        let some = self.b.icmp(IntCC::Ult, n, len);
        self.b.brif(some, more, &[], done, &[]);
        self.at(more);
        let (a, b) = (self.b.binary(BinaryOp::Iadd, a, n), self.b.binary(BinaryOp::Iadd, b, n));
        let back = std::mem::replace(&mut self.back, false);
        let (x, y) = (self.element(At::new(a), 0), self.element(At::new(b), 0));
        self.back = back;
        let ok = self.b.icmp(IntCC::Eq, x, y);
        self.need(ok, fail);
        let n = self.add(n, 1);
        self.b.def_var(k, n);
        self.b.jump(head, &[]);
        self.at(done);
    }

    fn look(&mut self, p: &Part, not: bool, toward: Toward, body: &Part, at: At, fail: Block) -> Result<(At, Block), String> {
        let slots = self.slots(p.groups);
        let again = self.left(p, fail);
        let (kept, used) = (self.kept.len(), self.b.use_var(self.used));
        let before = if not && !slots.is_empty() { self.before(&slots) } else { Vec::new() };
        let miss = if not { self.block() } else { fail };
        let back = std::mem::replace(&mut self.back, toward == Toward::Behind);
        let from = match toward {
            Toward::From(width) => {
                // Not so many elements before it: the body does not match.
                self.back = back;
                let pos = self.place(at);
                self.back = false;
                let there = self.cmp(IntCC::Uge, pos, width as i64);
                self.need(there, miss);
                At::new(self.add(pos, -(width as i64)))
            }
            _ if back == self.back => at,
            _ => {
                self.back = back;
                let pos = self.place(at);
                self.back = toward == Toward::Behind;
                At::new(pos)
            }
        };
        self.part(body, from, &Next::END, miss)?;
        self.back = back;
        // The other ways of the body are never tried.
        self.b.def_var(self.used, used);
        self.kept.truncate(kept);
        if not {
            self.b.jump(again, &[]);
            self.at(miss);
            if !slots.is_empty() {
                self.undo(&slots, &before);
            }
            return Ok((at, fail));
        }
        Ok((at, again))
    }
}

/// One of several that a match goes on with.
struct Way<'p> {
    part: &'p Part,
    begin: Block,
    /// Where it goes when it does not match,
    miss: Block,
    /// and when what follows does not, if it matches in one way only.
    done: Block,
}
