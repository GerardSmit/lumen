//! Take the store-only path of an initializer. The construction or own-member
//! lookup checks the change counter once. All additions must hold at that same
//! count, for this prototype and in this order, without calling guest code.
use super::super::births;
use super::{abi, added, borrowed, found, words, Bin, Block, IntCC, Kind, Lower, MemKind, Op, Rules, Type, Value};
use crate::ir::classes::initialization::{Field, Initialization, Parent, Start, Value as FieldValue};
use crate::ir::scalars::instances::{Exit, Guards, Source};
use std::mem::offset_of;

enum Target {
    Image(Value),
    Existing(Value),
}

enum Input {
    Scalar(Kind, Value),
    Word { at: Value, tag: Value, moves: bool },
}

#[derive(Default)]
pub(super) struct Checked {
    pub(super) columns: Vec<(Value, Value)>,
    /// The original birth record and the shape after all its additions.
    pub(super) image: Option<(Value, Value)>,
}

impl Lower<'_, '_, '_> {
    /// The shape after the additions that `sites` make to the empty object `e`, whose initializer is `function` and
    /// enters those of `parents`, which `prove` looks for. The record of the class keeps what this found, until a change
    /// is counted. Next time that is all to read, and no other class can be the base of one without such a change.
    fn ended(
        &mut self, stack: Value, e: &births::Empty, function: usize, sites: &[(u32, u32)], parents: &[Parent], miss: Block,
        prove: impl FnOnce(&mut Self) -> Result<Vec<Value>, String>,
    ) -> Result<Value, String> {
        let names: Vec<_> = sites.iter().map(|s| s.1).collect();
        let rules = self.rules.without(Rules::IGNORED_WRITES);
        let mut text = format!("{function} {rules:?} {names:?}");
        for p in parents { text += &format!(" {} {:?} {:?} {:?}", p.function, p.home, p.member, self.build.rule_index(p.rules)?); }
        let number = self.build.proof(text);
        let field = |offset: usize| offset as i32;
        let [known, prover, done] = std::array::from_fn(|_| self.b.create_block());
        let shape = self.b.append_block_param(done, Type::I64);
        let proven = self.b.load(MemKind::I64, e.birth, field(offset_of!(abi::Birth, proven)));
        let number = self.b.iconst(Type::I64, number as i64);
        let same = self.b.icmp(IntCC::Eq, proven, number);
        self.b.brif(same, known, &[], prover, &[]);

        self.b.switch_to_block(known);
        let ends = self.b.load(MemKind::I64, e.birth, field(offset_of!(abi::Birth, ends)));
        self.b.jump(done, &[ends]);

        self.b.switch_to_block(prover);
        let above = prove(self)?;
        let sites: Vec<_> = sites.iter().map(|s| s.0).collect();
        let ends = added::chain(&mut self.b, stack, &sites, e.shape, e.proto, e.changes, miss);
        let mut found = vec![(offset_of!(abi::Birth, proven), number), (offset_of!(abi::Birth, ends), ends)];
        found.extend(above.into_iter().enumerate().map(|(i, closure)| (Self::above(i), closure)));
        for (offset, value) in found { self.b.store(MemKind::I64, e.birth, value, field(offset)); }
        self.b.jump(done, &[ends]);
        self.b.switch_to_block(done);
        Ok(shape)
    }

    /// Validate the complete computation before entering the numeric leaf.
    /// The first layout checks the live counter. There is no guest code,
    /// allocation, release or cache refill between any of these reads or in
    /// the leaf. No address from a cache is passed to the leaf.
    pub(super) fn check_instances(&mut self, guards: &Guards, miss: Block) -> Result<Checked, String> {
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let mut layouts = Vec::with_capacity(guards.births.len());
        let mut classes = Vec::with_capacity(guards.births.len());
        let mut columns = vec![];
        let mut image = None;
        let mut now = None;
        if let Some(receiver) = &guards.receiver {
            let word = borrowed::word(&mut self.b, self.base, receiver.on as u32);
            let object = borrowed::object(&mut self.b, word, miss);
            let zero = self.b.iconst(Type::I64, 0);
            let borrowed::Told { shape, proto, mut slots, .. } = borrowed::told(&mut self.b, object, miss);
            let complete = self.b.icmp(IntCC::Ne, proto, zero);
            self.b.guard(complete, miss);
            if guards.members.iter().any(|m| matches!(self.f.code[m.pc].op, Op::HasAccessor { setter: true, .. })) {
                borrowed::grows(&mut self.b, object, miss);
            }
            // The place for stores is the same address as slots, or zero for a
            // frozen, closed or watched receiver. Each replaced word must
            // already be numeric. This also rejects deleted slots and holes.
            if receiver.columns.iter().any(|c| c.written) { slots = borrowed::open(&mut self.b, object).slots; }
            let available = self.b.icmp(IntCC::Ne, slots, zero);
            self.b.guard(available, miss);
            let fields = borrowed::Fields { shape, slots };
            let rules = self.build.rule_index(self.rules)?.unwrap_or(0);
            for c in &receiver.columns {
                let name = self.build.pool.add(&c.name);
                let slot = if let Some(key) = abi::ShapeSlots::key(name, u64::from(rules)) {
                    borrowed::index_field(&mut self.b, self.ctx, fields, 0, key, false, borrowed::Probe::Inline, miss)
                } else {
                    let site = self.build.field_site(self.unit, c.site);
                    borrowed::cached_field(&mut self.b, self.ctx, fields, site, miss)
                };
                columns.push((slot, borrowed::number(&mut self.b, slot, miss)));
            }
            layouts.push((shape, proto, births::changes(&mut self.b, stack)));
        }
        for (index, birth) in guards.births.iter().enumerate() {
            let word = match birth.class {
                Source::Argument(r) => borrowed::word(&mut self.b, self.base, r as u32),
                Source::Capture { index, cell: false } => self.capture(index as u32, miss),
                Source::Capture { index, cell: true } => self.captured_cell(index as u32, miss),
            };
            let class = borrowed::object(&mut self.b, word, miss);
            classes.push(class);
            let f = self.f;
            let sites: Vec<_> = birth.fields.iter().map(|&pc| {
                let Op::SetField { name, .. } = &f.code[pc].op else { unreachable!() };
                (self.build.field_site(self.unit, pc), self.build.pool.add(name))
            }).collect();
            let (e, shape) = self.checked_birth(class, (birth.asks, birth.function, &birth.parents), &sites, now, miss)?;
            if guards.exit.is_some_and(|e| e.layout == index) { image = Some((e.birth, shape)); }
            layouts.push((shape, e.proto, e.changes));
            now = Some(e.changes);
        }
        for member in &guards.members {
            let layout = layouts[member.layout];
            let f = self.f;
            let word = match &f.code[member.pc].op {
                Op::HasAccessor { name, setter, .. } => {
                    let (shape, proto, changes) = layout;
                    let bit = if *setter { abi::Lookup::STORES } else { 0 };
                    let index = self.build.pool.add(name);
                    let name = self.int(index);
                    let rules = self.build.rule_index(self.rules)?.unwrap_or(0);
                    let rules = self.b.iconst(Type::I64, i64::from(rules));
                    let record = found::probe_in(&mut self.b, stack, rules, shape, name, bit, miss);
                    found::accessor_kind(&mut self.b, record, *setter, miss);
                    // A fresh table is open by t_image. For a borrowed
                    // receiver the setter permission was checked above.
                    found::holds_for(&mut self.b, record, proto, changes, miss);
                    let offset = self.b.iconst(Type::I64, offset_of!(abi::Lookup, value) as i64);
                    self.b.binary(Bin::Iadd, record, offset)
                }
                Op::GetField { called: true, .. } => {
                    let site = self.build.field_site(self.unit, member.pc);
                    let (_, record) = self.method_entry(site, miss);
                    borrowed::inherited(&mut self.b, record, layout, miss)
                }
                _ => return Err("invalid instance member guard".into()),
            };
            let closure = borrowed::object(&mut self.b, word, miss);
            let data = self.check_callee(closure, member.function as u32, miss)?;
            if let Some(c) = member.class {
                // The exact marker includes the capture count. Check the
                // actual word even when two closures share that marker.
                let zero = self.b.iconst(Type::I64, 0);
                let present = self.b.icmp(IntCC::Ne, data, zero);
                self.b.guard(present, miss);
                let at = borrowed::word(&mut self.b, data, c.index as u32);
                let word = if c.cell { self.cell_word(at, miss) } else { at };
                let actual = borrowed::object(&mut self.b, word, miss);
                let same = self.b.icmp(IntCC::Eq, actual, classes[c.layout]);
                self.b.guard(same, miss);
            }
        }
        Ok(Checked { columns, image })
    }

    /// An instance with the shape `shape`, whose `count` fields are the next thing to be written, and where they lie.
    fn take_instance(&mut self, birth: Value, shape: Value, count: usize, miss: Block) -> (Value, Value) {
        let (new, made) = (self.b.create_block(), self.b.create_block());
        let slot = self.b.append_block_param(made, Type::I64);
        let proto = self.b.load(MemKind::I64, birth, offset_of!(abi::Birth, proto) as i32);
        let waited = births::again(&mut self.b, shape, proto, new);
        self.b.jump(made, &[waited]);
        self.b.switch_to_block(new);
        let taken = births::take(&mut self.b, birth, miss);
        births::make(&mut self.b, birth, taken, 1, Some((shape, count as u32)));
        self.b.jump(made, &[taken]);
        self.b.switch_to_block(made);
        let offset = self.b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS));
        (slot, self.b.binary(Bin::Iadd, slot, offset))
    }

    fn publish_instance(&mut self, slot: Value, object: u32) -> Result<(), String> {
        self.replace(object)?;
        let cell = borrowed::word(&mut self.b, self.base, object);
        births::put_object(&mut self.b, cell, slot);
        Ok(())
    }

    /// The numeric leaf cannot invalidate the checked image. Taking a
    /// slot can still fail, before anything is published. Only the object
    /// is live alongside unchanged parameters at this handler-free entry.
    pub(super) fn resume_with_instance(
        &mut self, exit: Exit, (birth, shape): (Value, Value), extra: &[Value], miss: Block,
    ) -> Result<(), String> {
        let (&flag, fields) = extra.split_first().ok_or("missing instance exit")?;
        let (resume, ordinary) = (self.b.create_block(), self.b.create_block());
        let zero = self.b.f64const(0.0);
        let needed = self.b.fcmp(lumen_codegen::FloatCC::Ne, flag, zero);
        self.b.brif(needed, resume, &[], ordinary, &[]);
        self.b.switch_to_block(resume);
        let (slot, slots) = self.take_instance(birth, shape, fields.len(), miss);
        for (i, &v) in fields.iter().enumerate() {
            self.put_promoted(slots, (i as u32 * abi::WORD_BYTES) as i32, Kind::Num, v)?;
        }
        self.publish_instance(slot, exit.object as u32)?;
        let to = self.entry((self.flow.none(), exit.pc))?;
        self.b.jump(to, &[]);
        self.b.switch_to_block(ordinary);
        self.known.clear();
        Ok(())
    }

    fn named_sites(&mut self, p: &Initialization, sites: Vec<u32>) -> Vec<(u32, u32)> {
        sites.into_iter().zip(&p.fields).map(|(site, field)| (site, self.build.pool.add(&field.name))).collect()
    }

    const fn above(index: usize) -> usize { offset_of!(abi::Birth, above) + 8 * index }

    /// The captured word with the number `index` in the environment `env` of a function that has as many.
    fn captured_in(&mut self, env: Value, index: usize, miss: Block) -> Value {
        let zero = self.b.iconst(Type::I64, 0);
        let present = self.b.icmp(IntCC::Ne, env, zero);
        self.b.guard(present, miss);
        borrowed::word(&mut self.b, env, index as u32)
    }

    /// Validate the same image, function and ordered additions whether the
    /// object is needed now or its fields will live in ordinary registers.
    /// `now` is the change counter where a test of it has passed on the way here.
    fn checked_birth(
        &mut self, class: Value, (asks, function, parents): (bool, usize, &[Parent]), sites: &[(u32, u32)], now: Option<Value>, miss: Block,
    ) -> Result<(births::Empty, Value), String> {
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let e = births::empty(&mut self.b, stack, class, asks, sites.len() as u32, now, miss);
        let first = self.check_callee(e.closure, function as u32, miss)?;
        let shape = self.ended(stack, &e, function, sites, parents, miss, |l| {
            let (mut class, mut env, mut found) = (class, first, vec![]);
            for parent in parents {
                // A constructor copied from another class can have the same
                // function number. Check the home it used for GetPrototype.
                if let Some(index) = parent.home {
                    let at = l.captured_in(env, index, miss);
                    let home = borrowed::object(&mut l.b, at, miss);
                    let same = l.b.icmp(IntCC::Eq, home, class);
                    l.b.guard(same, miss);
                }
                // A class that had an instance has fields, and so does one with an initializer.
                let view = l.b.load(MemKind::I64, class, abi::VIEW_OFFSET as i32);
                let base = borrowed::prototype(&mut l.b, stack, view);
                class = borrowed::object(&mut l.b, base, miss);
                let index = l.build.pool.add(&parent.member);
                let name = l.int(index);
                let rules = l.build.rule_index(parent.rules)?.unwrap_or(0);
                let rules = l.b.iconst(Type::I64, i64::from(rules));
                let (record, _) = births::own_initializer(&mut l.b, (stack, rules), class, name, true, Some(e.changes), miss);
                let closure = l.b.load(MemKind::I64, record, offset_of!(abi::Lookup, value) as i32 + abi::BITS_OFFSET as i32);
                env = l.check_callee(closure, parent.function as u32, miss)?;
                found.push(closure);
            }
            Ok(found)
        })?;
        let mut env = first;
        for (i, parent) in parents.iter().enumerate() {
            for &(index, method) in &parent.cells {
                let at = self.captured_in(env, index, miss);
                let word = self.cell_word(at, miss);
                if let Some(function) = method {
                    let closure = borrowed::object(&mut self.b, word, miss);
                    self.check_callee(closure, function as u32, miss)?;
                } else {
                    borrowed::require(&mut self.b, word, abi::NIL, miss);
                }
            }
            // A function can get other code without a change that is counted.
            let closure = self.b.load(MemKind::I64, e.birth, Self::above(i) as i32);
            env = self.check_callee(closure, parent.function as u32, miss)?;
        }
        Ok((e, shape))
    }

    /// The skipped intermediate writes must have no owners. A release in
    /// their midst could invalidate a subsequent addition. What an earlier turn
    /// of a loop left in registers that nothing reads is released here, before
    /// any cache is read.
    fn guard_scratch(&mut self, p: &Initialization, miss: Block) -> Result<(), String> {
        let held = p.scratch_owners(|r| self.known_plain(r));
        let (stale, held): (Vec<_>, Vec<_>) = held.into_iter().partition(|&r| self.ends.free_at(self.pc, r as usize));
        words::guard_unowned(&mut self.b, self.base, held, miss);
        if stale.is_empty() { return Ok(()); }
        let any = words::any_counted(&mut self.b, self.base, stale.iter().copied());
        let (release, clear) = (self.b.create_block(), self.b.create_block());
        self.b.brif(any, release, &[], clear, &[]);
        self.b.switch_to_block(release);
        for run in stale.chunk_by(|a, b| a + 1 == *b) { self.clear_words(run[0], run[0] + run.len() as u32)?; }
        self.b.jump(clear, &[]);
        self.b.switch_to_block(clear);
        Ok(())
    }

    /// The instruction that `found` knows on the way from `at`, which has no branches.
    fn leads_to<T>(&self, mut at: usize, found: impl Fn(usize, &Op) -> Option<T>) -> Option<(usize, T)> {
        for _ in 0..self.f.code.len() {
            let op = &self.f.code.get(at)?.op;
            if let Some(it) = found(at, op) { return Some((at, it)); }
            at = match *op {
                Op::Jump { to } => to,
                _ if op.ends() || op.target().is_some() => return None,
                _ => at + 1,
            };
        }
        None
    }

    /// Whether a guard whose construction is at `other` finds the same as long as no change is counted. The variables
    /// that the initializer of a based class reads change without that, and so does how the library goes over its values.
    pub(super) fn guards_by_count(&self, other: usize) -> bool {
        self.leads_to(other, |pc, op| matches!(op, Op::Instance { .. }).then(|| self.initializations.get(&pc)))
            .and_then(|(_, plan)| plan).is_some_and(|p| p.parents.iter().all(|p| p.cells.is_empty()) && !p.steps)
    }

    /// `dst =` the method `name` that an object with the prototype in the register `proto` inherits, where the read that
    /// `other` leads to found one last.
    pub(super) fn get_inherited(&mut self, dst: usize, proto: u32, name: &super::Const, other: usize) -> Result<(), String> {
        let at = self.inherited_at(proto, name, other)?;
        self.read_slot(dst as u32, at, None, None)
    }

    /// The address of what [`Self::get_inherited`] reads.
    pub(super) fn inherited_at(&mut self, proto: u32, name: &super::Const, other: usize) -> Result<Value, String> {
        if self.rules.has(Rules::NAMES_CALLEES) { self.missed.insert(other, self.spellings.clone()); }
        let miss = self.at(other)?;
        let read = self.leads_to(other, |_, op| {
            matches!(op, Op::GetField { name: n, called: true, .. } | Op::GetParent { name: n, .. } if n == name).then_some(())
        });
        let site = match read {
            Some((at, ())) if !self.cold() => self.build.field_site(self.unit, at),
            _ => 0,
        };
        let (kept, proto) = (self.kept(), self.bits(MemKind::I64, proto));
        self.found_again(kept, Some(proto), |l| {
            let (stack, record) = l.method_entry(site, miss);
            let changes = births::changes(&mut l.b, stack);
            // The object has no field of that name, whatever shape it would have, so the one of the record says nothing.
            let shape = l.b.load(MemKind::I64, record, offset_of!(abi::Method, shape) as i32);
            Ok(borrowed::inherited(&mut l.b, record, (shape, proto, changes), miss))
        })
    }

    fn kept(&self) -> Option<super::typed::Kept> { self.overlay.as_ref().and_then(super::typed::Overlay::kept) }

    pub(super) fn guard_instance(&mut self, dst: usize, class: usize, values: &[usize], span: usize, other: usize) -> Result<(), String> {
        // The slow arm is also the source of the caches. Requiring the
        // same end matters if a loop preheader shortened the plan.
        if self.rules.has(Rules::NAMES_CALLEES) { self.missed.insert(other, self.spellings.clone()); }
        let miss = self.at(other)?;
        let start = self.leads_to(other, |pc, op| matches!(op, Op::Instance { .. }).then(|| self.initializations.get(&pc)));
        let plan = start.and_then(|(other, plan)| plan.map(|p| (other, p))).filter(|(other, p)| !self.cold() && p.class == class && p.next - other == span
            && !self.rules.has(Rules::NIL_REMOVES) && values.iter().copied().eq(p.fields.iter().filter_map(Field::input))).map(|(_, p)| p.clone());
        let Some(p @ Initialization { start: Start::New { asks }, .. }) = plan else {
            let never = self.int(0);
            self.check(never, miss);
            return Ok(());
        };
        let sites: Vec<_> = p.fields.iter().map(|field| self.build.field_site(self.unit, field.pc)).collect();
        if sites.contains(&0) {
            let never = self.int(0);
            self.check(never, miss);
            return Ok(());
        }
        if self.overlay.is_none() { self.guard_scratch(&p, miss)?; } else {
            // What a loan or something kept relies on could go with these.
            let held = p.scratch_owners(|r| self.known_plain(r));
            words::guard_unowned(&mut self.b, self.base, held, miss);
        }
        let (kept, class) = (self.kept(), self.object(class as u32, miss));
        let sites = self.named_sites(&p, sites);
        let proto = self.found_again(kept, Some(class), |l| {
            if p.steps { l.check_steps(miss); }
            Ok(l.checked_birth(class, (asks, p.function, &p.parents), &sites, None, miss)?.0.proto)
        })?;
        for &r in values {
            let tag = self.tag(r as u32);
            let hole = self.int(abi::HOLE);
            let set = self.b.icmp(IntCC::Ne, tag, hole);
            self.b.guard(set, miss);
        }
        // No cache pointer crosses even the first release. Only an exit
        // that actually rebuilds the object needs a prototype owner.
        if !self.ends.ends(self.pc, dst) {
            // An earlier turn of a loop has often left it there.
            let (held, bits) = (self.tag(dst as u32), self.bits(MemKind::I64, dst as u32));
            let tag = self.int(abi::REF);
            let tests = [self.b.icmp(IntCC::Eq, held, tag), self.b.icmp(IntCC::Eq, bits, proto)];
            let there = self.all(&tests);
            let [new, free, done] = std::array::from_fn(|_| self.b.create_block());
            self.b.brif(there, done, &[], new, &[]);
            self.b.switch_to_block(new);
            let slot = borrowed::word(&mut self.b, self.base, dst as u32);
            self.vacate_slot(slot, free, miss)?;
            self.b.switch_to_block(free);
            self.retain(tag, proto);
            self.put(dst as u32, tag, MemKind::I64, proto);
            self.b.jump(done, &[]);
            self.b.switch_to_block(done);
            self.known.insert(dst as u32, abi::REF);
        }
        Ok(())
    }

    pub(super) fn initialize_fields(&mut self, p: &Initialization, promoted: &[(u32, Kind, Value)]) -> Result<(), String> {
        let (class, object, init) = (p.class as u32, p.object as u32, p.init as u32);
        let existing = matches!(p.start, Start::Existing { .. });
        if promoted.iter().any(|&(r, _, _)| r == class || existing && r == object) { return Ok(()); }
        let sites: Vec<_> = p.fields.iter().map(|field| self.build.field_site(self.unit, field.pc)).collect();
        if sites.contains(&0) { return Ok(()); }
        let miss = self.b.create_block();
        if p.steps { self.check_steps(miss); }
        self.guard_scratch(p, miss)?;
        let class = self.object(class, miss);
        let cell = borrowed::word(&mut self.b, self.base, object);
        let count = self.b.iconst(Type::I64, p.fields.len() as i64);
        let (target, shape) = match &p.start {
            Start::New { asks } => {
                let sites = self.named_sites(p, sites);
                let (e, shape) = self.checked_birth(class, (*asks, p.function, &p.parents), &sites, None, miss)?;
                (Target::Image(e.birth), shape)
            }
            Start::Existing { member } => {
                self.record_rules()?;
                let index = self.build.pool.add(member);
                let name = self.int(index);
                let (stack, rules) = found::recorded(&mut self.b, self.ctx);
                let (record, now) = births::own_initializer(&mut self.b, (stack, rules), class, name, false, None, miss);
                let closure = self.b.load(MemKind::I64, record, offset_of!(abi::Lookup, value) as i32 + abi::BITS_OFFSET as i32);
                let on = borrowed::object(&mut self.b, cell, miss);
                let fits = self.b.create_block();
                added::room(&mut self.b, on, count, fits, miss);
                self.b.switch_to_block(fits);
                let shape = self.b.load(MemKind::I64, on, abi::RECORD_SHAPE as i32);
                let proto = self.b.load(MemKind::I64, on, abi::RECORD_PROTO as i32);
                self.check_callee(closure, p.function as u32, miss)?;
                let shape = added::chain(&mut self.b, stack, &sites, shape, proto, now, miss);
                (Target::Existing(on), shape)
            }
        };
        let mut inputs = Vec::with_capacity(p.fields.len());
        for field in &p.fields {
            let src = match &field.value {
                FieldValue::Input(src) => *src,
                FieldValue::Constant(value) => {
                    // Copy the immutable word, including its owner for
                    // long text. A pool entry can never be handed over.
                    let index = self.build.pool.add(value);
                    let at = borrowed::constant_at(&mut self.b, self.ctx, index);
                    let tag = borrowed::tag(&mut self.b, at);
                    inputs.push(Input::Word { at, tag, moves: false });
                    continue;
                }
            };
            let r = src as u32;
            if let Some(&(_, k, v)) = promoted.iter().find(|&&(reg, _, _)| reg == r) {
                inputs.push(Input::Scalar(k, v));
            } else {
                let at = borrowed::word(&mut self.b, self.base, r);
                let tag = self.tag(r);
                let hole = self.int(abi::HOLE);
                let set = self.b.icmp(IntCC::Ne, tag, hole);
                self.b.guard(set, miss);
                if self.rules.has(Rules::NIL_REMOVES) {
                    let nil = self.int(abi::NIL);
                    let adds = self.b.icmp(IntCC::Ne, tag, nil);
                    self.b.guard(adds, miss);
                }
                // Several forwarded arguments can be copies of the
                // same incoming owner, already dead at the first store.
                let moves = !self.known_plain(r) && self.ends.ends(field.pc, src)
                    && !p.fields[inputs.len() + 1..].iter().any(|later| later.input() == Some(src))
                    && !p.kept.iter().any(|(_, value)| *value == Some(FieldValue::Input(src)));
                inputs.push(Input::Word { at, tag, moves });
            }
        }

        // take is the last operation that can miss. Fill only words without
        // an owner, and publish the object before releasing any.
        let (slot, slots) = match target {
            Target::Image(birth) => {
                let (slot, slots) = self.take_instance(birth, shape, p.fields.len(), miss);
                (Some(slot), slots)
            }
            Target::Existing(on) => (None, borrowed::own_fields(&mut self.b, on).slots),
        };
        for (i, input) in inputs.into_iter().enumerate() {
            let offset = (i as u32 * abi::WORD_BYTES) as i32;
            match input {
                Input::Scalar(k, v) => { self.put_promoted(slots, offset, k, v)?; }
                Input::Word { at, tag, moves } => {
                    let offset = self.b.iconst(Type::I64, i64::from(offset));
                    let to = self.b.binary(Bin::Iadd, slots, offset);
                    added::give(&mut self.b, at, tag, to, moves);
                }
            }
        }
        if let Some(slot) = slot {
            self.publish_instance(slot, object)?;
        } else if let Target::Existing(on) = target {
            added::publish(&mut self.b, on, shape, count);
        }
        if !self.known_plain(init) { self.release_word(init)?; }
        for (r, value) in &p.kept {
            let from = match value {
                None => borrowed::word(&mut self.b, self.base, object),
                Some(FieldValue::Input(src)) => {
                    if let Some(&(_, k, v)) = promoted.iter().find(|&&(reg, _, _)| reg as usize == *src) {
                        self.put_promoted(self.base, (*r as u32 * abi::WORD_BYTES) as i32, k, v)?;
                        continue;
                    }
                    borrowed::word(&mut self.b, self.base, *src as u32)
                }
                Some(FieldValue::Constant(value)) => {
                    let index = self.build.pool.add(value);
                    borrowed::constant_at(&mut self.b, self.ctx, index)
                }
            };
            let tag = borrowed::tag(&mut self.b, from);
            let to = borrowed::word(&mut self.b, self.base, *r as u32);
            words::copy_into(&mut self.b, from, tag, to);
        }
        let next = self.at(p.next)?;
        self.b.jump(next, &[]);
        self.b.switch_to_block(miss);
        self.known.clear();
        Ok(())
    }
}
