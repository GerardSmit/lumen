//! Fields in the typed body. For arguments and loans, try the site's first layout before the shape index.
//! A shared helper checks other layouts and the program's record (see `located.rs`) before leaving for the general body.
//!
//! What was looked up of an object stays true of it as long as its register does and nothing runs that could give it
//! another shape. So the shape and the address of the fields stay in variables beside the register, and the next read
//! begins with those. A field that was found is not looked up again either: its place is known as long.
//! That ends where loans end: [`Typed::plan`] says so, and [`Typed::follow_shapes`] follows it.
use super::*;
use super::loans::{Loans, Plan};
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
const OWN: u32 = 1 << 28;

/// What is known of the object of a field before the instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Had { Nothing, Object, Place, Own }

/// How many instructions before a store are searched for another use of the field.
const NEAR: usize = 48;

/// Whether the function used the field before that the store at `pc` replaces, so that the object mostly has it.
/// This decides what is worth it: a store that adds a field would leave for the general body every time.
pub(super) fn replaces(f: &ir::Function, pc: usize) -> bool {
    let ir::Op::SetField { on, name, .. } = &f.code[pc].op else { return false };
    for i in f.code[..pc].iter().rev().take(NEAR) {
        let mut written = false;
        i.op.visit(&mut |r, writes| written |= writes && r == *on);
        if written { return false; }
        match &i.op {
            ir::Op::GetField { on: other, name: same, called: false, .. } | ir::Op::SetField { on: other, name: same, .. }
                if other == on && same == name => return true,
            _ => {}
        }
    }
    false
}

/// What the store of a register does, by what is known of its value.
pub(super) fn storable(kind: Option<Kind>) -> bool { kind.is_none_or(|k| k == Kind::Num || k.ty().is_none()) }

impl Typed {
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
        if native || !self.reads_straight(pc, before) || reading.is_some_and(|(_, known)| known) { return; }
        if let Some(&(on, src)) = self.fields.get(&pc) {
            if u.writes.contains(&on) { return; }
            shaped.insert(on);
            let Some(&place) = self.places.get(&pc) else { return };
            shaped.insert(place);
            if src.is_some() { shaped.insert(place | OWN); }
        }
    }
}

impl Lower<'_, '_, '_> {
    /// The address of the word that the field of the current instruction has for the object in `on`. With `had` the
    /// object is known already, and it is known after this in any case. With `own` only a slot of the object
    /// itself counts. Control goes to `bail` with nothing changed when the field is not known. The address is kept as `place`.
    pub(super) fn straight_slot(&mut self, on: u32, had: Had, place: Option<u32>, own: bool, bail: Block) -> Result<Value, String> {
        if let (Some(place), true) = (place, had == Had::Own || had == Had::Place && !own) { return Ok(self.numbers(bail)?.get(place, Type::I64)); }
        let f = self.f;
        let (ir::Op::GetField { name, .. } | ir::Op::SetField { name, .. }) = &f.code[self.pc].op else { return Err("no field".into()) };
        let name = self.build.pool.add(name);
        let rules = self.build.rule_index(self.rules)?.unwrap_or(0);
        let (object, fields) = if had != Had::Nothing {
            let object = self.bits(MemKind::I64, on);
            let mut n = self.numbers(bail)?;
            (object, borrowed::Fields { shape: n.get(on | SHAPE, Type::I64), slots: n.get(on | SLOTS, Type::I64) })
        } else {
            let object = self.object(on, bail);
            let fields = borrowed::fields(&mut self.b, object, bail);
            let mut n = self.numbers(bail)?;
            n.set(on | SHAPE, fields.shape, Type::I64);
            n.set(on | SLOTS, fields.slots, Type::I64);
            (object, fields)
        };
        let (other, done) = (self.b.create_block(), self.b.create_block());
        let word = self.b.append_block_param(done, Type::I64);
        if let Some(key) = abi::ShapeSlots::key(name, u64::from(rules)) {
            // The object can be at the end of a chain of loads. Read the slot independently.
            // A store already has to wait for the object's view and write permission.
            if !own && ((on as usize) < f.params || self.overlay.as_ref().is_some_and(|o| o.lent.contains(&on))) {
                let more = self.b.create_block();
                let site = self.build.field_site(self.unit, self.pc);
                let at = borrowed::first_field(&mut self.b, self.ctx, fields, site, other, more);
                self.b.jump(done, &[at]);
                self.b.switch_to_block(more);
            }
            let at = borrowed::indexed_field(&mut self.b, fields, key, other);
            self.b.jump(done, &[at]);
        } else {
            self.b.jump(other, &[]);
        }
        self.b.switch_to_block(other);
        let at = self.locate(object, fields, name, own)?;
        let none = self.b.iconst(Type::I64, 0);
        let found = self.b.icmp(IntCC::Ne, at, none);
        self.b.guard(found, bail);
        self.b.jump(done, &[at]);
        self.b.switch_to_block(done);
        if let Some(place) = place { self.numbers(bail)?.set(place, word, Type::I64); }
        Ok(word)
    }

    /// Replace a field that the object has by the value of `src`, see [`Typed::plan`]. A number replaces what has no
    /// owner. Anything else replaces everything: loans get owners before that, and what was there goes last.
    pub(super) fn straight_store(&mut self, t: &Typed, (on, src): (u32, u32), before: &Regs, had: Had, bail: Block) -> Result<(), String> {
        let at = self.straight_slot(on, had, t.places.get(&self.pc).copied(), true, bail)?;
        let object = self.bits(MemKind::I64, on);
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        let writes = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, writes) as i32);
        let none = self.b.iconst(Type::I64, 0);
        let open = self.b.icmp(IntCC::Ne, writes, none);
        self.b.guard(open, bail);
        let (hole, reference) = (self.int(abi::HOLE), self.int(abi::REF));
        let old = self.b.load(MemKind::I64, at, abi::TAG_OFFSET as i32);
        let old_tag = self.b.convert(ConvOp::Wrap, Type::I32, old);
        let present = self.b.icmp(IntCC::Ne, old_tag, hole);
        self.b.guard(present, bail);
        if before.get(&src) == Some(&Kind::Num) {
            let plain = self.b.icmp(IntCC::Ult, old_tag, reference);
            self.b.guard(plain, bail);
            let v = self.numbers(bail)?.get(src, Type::F64);
            let tag = self.int(abi::NUM);
            self.put_tag(at, 0, tag);
            self.b.store(MemKind::F64, at, v, abi::BITS_OFFSET as i32);
            return Ok(());
        }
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
        // From here on nothing leaves. The new value gets its owner while everything still has its old one.
        let live = &t.live[&self.pc];
        self.give_owners(|r| live.contains(&r))?;
        direct::retain(&mut self.b, tag, bits);
        self.b.store(MemKind::I64, at, head, abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I64, at, bits, abi::BITS_OFFSET as i32);
        // The object's own functions may be others now.
        #[cfg(target_pointer_width = "64")]
        {
            let zero = self.int(0);
            self.b.store(MemKind::I32, view, zero, std::mem::offset_of!(abi::Direct, own_native) as i32);
        }
        let (counted, done) = (self.b.create_block(), self.b.create_block());
        let held = self.b.icmp(IntCC::Uge, old_tag, reference);
        self.b.brif(held, counted, &[], done, &[]);
        self.b.switch_to_block(counted);
        // The scratch register is NIL before and after.
        let scratch = self.scratch;
        self.put_word(scratch, old, old_bits);
        self.known.remove(&scratch);
        self.vacate(scratch)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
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

    /// Numbers are expected everywhere but in what the function captured.
    pub fn hinted(f: &ir::Function) -> impl Fn(usize, Option<u32>) -> ir::Type + '_ {
        move |pc, r| if r.is_none() && matches!(f.code[pc].op, Op::GetCapture { .. }) { ir::Type::Any } else { ir::Type::Num }
    }

    /// The typed body of a function of two parameters, its first state, and the module with it.
    pub fn typed(code: impl FnOnce(&mut Builder)) -> (Typed, usize, ir::Module) {
        let mut b = Builder::new("f", 2);
        code(&mut b);
        let m = ir::Module { init: vec![], functions: vec![b.finish().unwrap()], rules: RULES, ..Default::default() };
        let f = &m.functions[0];
        let flow = Flow::of(f).unwrap();
        let acts = super::super::super::super::twin::acts_of(&m, 0);
        let policy = Policy { rules: RULES, guess: Kind::Num, suspends: false, packed: false, expects: false };
        let mut t = Typed::of(f, &flow, &acts, policy, &Default::default(), &|_| false, &hinted(f)).unwrap();
        t.find_loans(f, &ir::live::Ends::of(f), &Around { windows: &|_| vec![], fields: &|_| true, warm: &|_| true });
        let start = flow.start();
        (t, start, m)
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
            // What goes here can be the last to hold something.
            store(b, 0, "b", 1);
            read(b, r + 3, 0, "d");
            b.ret([r + 3]);
        });
        assert_eq!(t.fields.keys().copied().collect::<Vec<_>>(), [0, 1, 3, 4, 5, 6]);
        let known: Vec<bool> = (0..7).map(|pc| t.shapes[&(start, pc)].contains(&0)).collect();
        assert_eq!(known, [false, true, true, true, true, true, false]);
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
    fn only_a_store_of_a_field_that_was_used_has_one_way() {
        let of = |code: &dyn Fn(&mut Builder)| {
            let mut b = Builder::new("f", 2);
            code(&mut b);
            let end = b.reg();
            b.ret([end]);
            let f = b.finish().unwrap();
            let pc = f.code.iter().rposition(|i| matches!(i.op, Op::SetField { .. })).unwrap();
            replaces(&f, pc)
        };
        assert!(!of(&|b| store(b, 0, "x", 1)));
        assert!(of(&|b| { let r = b.reg(); read(b, r, 0, "x"); store(b, 0, "x", 1); }));
        assert!(of(&|b| { store(b, 0, "x", 1); store(b, 0, "x", 1); }));
        assert!(!of(&|b| { let r = b.reg(); read(b, r, 1, "x"); read(b, r, 0, "y"); store(b, 0, "x", 1); }));
        // Another object is there now.
        assert!(!of(&|b| { read(b, 0, 0, "x"); store(b, 0, "x", 1); }));
        assert_eq!([None, Some(Kind::Num), Some(Kind::Nil), Some(Kind::Object), Some(Kind::Int), Some(Kind::Bool)].map(storable),
            [true, true, true, true, false, false]);
    }
}
