//! Borrow the current span and checked captures once. Until the scan
//! completes, only effect-free code can run and nothing is published.
use super::*;
use lumen_codegen::Signature;
use twin::{Argument, Callback, Operation, Stream};

const SCAN: u32 = (1 << 27) + 0x60_0000;
// Private to scan helpers. A typed span always carries a concrete element code.
const WORDS: i64 = -1;
const ABSENT: i64 = 2;

/// The closure, argument copies and method call form a straight-line
/// path. Track their physical sources at the start of the path. Only
/// the result of the method may survive it.
#[derive(Clone, Debug)]
pub(super) struct Projection {
    pub call: usize,
    function: u32,
    on: u32,
    seed: Option<u32>,
    result: u32,
    dead: Vec<u32>,
}

fn projection(
    f: &ir::Function, call: usize, ends: &ir::live::Ends, unit: u32,
) -> Option<(usize, Projection)> {
    let Op::Call { callee, args, receiver: Some(on), results } = &f.code.get(call)?.op else { return None };
    if args.open || !(1..=2).contains(&args.regs.len()) || *results != Results::one(*callee)
        || call + 1 >= f.code.len() { return None; }
    let start = (0..call).rev().find(|&pc| !matches!(f.code[pc].op, Op::Copy { .. }))?;
    let Op::Closure { dst, function, .. } = &f.code[start].op else { return None };
    if *function as u32 != unit { return None; }
    let mut source = BTreeMap::from([(*dst as u32, Argument::Fresh)]);
    let mut dead = BTreeSet::from([*dst]);
    for pc in start + 1..call {
        let Op::Copy { dst, src } = &f.code[pc].op else { return None };
        Argument::copy(&mut source, *dst, *src);
        dead.insert(*dst);
        // A last-use copy can move an owner out of the source.
        if ends.ends(pc, *src) { dead.insert(*src); }
    }
    let read = |r: Reg| Argument::read(&source, r as u32).slot();
    if read(args.regs[0]).is_some() { return None; }
    let seed = if args.regs.len() == 2 { Some(read(args.regs[1])?) } else { None };
    // A method can also consume its original arguments in place.
    for &r in args.regs.iter().chain([on]) {
        if ends.ends(call, r) { dead.insert(r); }
    }
    dead.remove(callee);
    if !dead.iter().all(|&r| ends.ends(call, r) && unnamed_range(f, r as u32, r as u32 + 1)) { return None; }
    Some((start, Projection {
        call, function: read(*callee)?, on: read(*on)?, seed, result: *callee as u32,
        dead: dead.into_iter().map(|r| r as u32).collect(),
    }))
}

pub(super) fn projections(
    f: &ir::Function, m: &ir::Module, streams: &BTreeMap<usize, Stream>, ends: &ir::live::Ends,
) -> BTreeMap<usize, Projection> {
    let mut plans = BTreeMap::new();
    for (&call, stream) in streams {
        let [(cb, _)] = stream.steps.as_slice() else { continue };
        if !matches!(stream.op, Operation::Method(_)) { continue; }
        let Some((pc, plan)) = projection(f, call, ends, cb.unit) else { continue };
        let rules = m.rules_at(f, call);
        if !rules.has(Rules::LIVE_CALLBACK_ITEMS) || (pc..call).any(|p| m.rules_at(f, p) != rules) { continue; }
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
            eprintln!("[llvm] projected callback {} at {pc} through {call}", cb.unit);
        }
        plans.insert(pc, plan);
    }
    plans
}

fn needs_context(cb: &Callback) -> bool {
    cb.item.borrowed() || cb.captures.iter().any(|c| c.kind().borrowed())
}

fn borrowed_items(stream: &Stream) -> bool {
    matches!(stream.op, Operation::Method(_)) && stream.steps.first().is_some_and(|(cb, _)| cb.item.borrowed())
}


impl Lower<'_, '_, '_> {
    fn runs(&mut self, r: u32, unit: u32, miss: Block) -> Result<Value, String> {
        let reference = self.has_tag(r, abi::REF);
        self.check(reference, miss);
        let bits = self.bits(MemKind::I64, r);
        self.check_callee(bits, unit, miss)
    }

    fn scan_captures(
        &mut self, cb: &Callback, args: &mut Vec<Value>, literal: Option<&[Capture]>, miss: Block,
    ) -> Result<(), String> {
        let root = if let Some(captures) = literal {
            Environment::Literal(captures)
        } else {
            Environment::Data(self.runs(cb.reg, cb.unit, miss)?)
        };
        let children = self.checked_children((root, cb.unit), &cb.children, miss)?;
        #[cfg(target_pointer_width = "64")]
        for guard in &cb.library { self.check_library(guard, miss); }
        if needs_context(cb) { args.push(self.ctx); }
        for &input in &cb.captures {
            args.push(self.checked_capture(root, &children, input, miss)?);
        }
        Ok(())
    }

    pub(super) fn call_function(&mut self, a: u32, b: u32, c: u32, imm: u32, hands: bool) -> Result<(), String> {
        let ordinary = |l: &mut Self| l.ordinary_call_function(a, b, c, imm, hands);
        let Some(stream) = self.streams.get(&self.pc).cloned() else { return ordinary(self) };
        // The general call already needs this one-based site. A second
        // lowering of the same instruction reuses the same scan function.
        let private = self.scratch - 1;
        let site = self.build.call_site(self.unit, self.pc);
        if !(1..(1 << 20)).contains(&site) {
            if !matches!(stream.op, Operation::Method(_)) {
                let nil = self.int(abi::NIL);
                self.put_tag(self.base, (private * abi::WORD_BYTES) as i32, nil);
            }
            return ordinary(self);
        }
        let miss = self.b.create_block();
        match stream.op {
            Operation::Consume { unit } => {
                let at = (private * abi::WORD_BYTES) as i32;
                let tag = self.b.load(MemKind::I32, self.base, at + abi::TAG_OFFSET as i32);
                let nil = self.int(abi::NIL);
                self.put_tag(self.base, at, nil);
                let num = self.int(abi::NUM);
                let ready = self.b.icmp(IntCC::Eq, tag, num);
                self.check(ready, miss);
                self.runs(a, unit, miss)?;
                let sum = self.bits(MemKind::F64, private);
                self.store(a, abi::NUM, MemKind::F64, sum)?;
            }
            Operation::Produce { unit, seed, .. } => {
                // Even when the producer matches, the consumer can be
                // rebound. Create the original (unprimed) generator in
                // either case. A different consumer sees it untouched.
                let nil = self.int(abi::NIL);
                self.put_tag(self.base, (private * abi::WORD_BYTES) as i32, nil);
                self.runs(a, unit, miss)?;
                self.check_steps(miss);
                let seed = self.b.f64const(seed);
                let (_, sum) = self.scan(SCAN + site, &stream, seed, None, miss)?;
                let num = self.int(abi::NUM);
                self.put(private, num, MemKind::F64, sum);
                self.b.jump(miss, &[]);
                self.b.switch_to_block(miss);
                self.known.clear();
                return ordinary(self);
            }
            Operation::Method(_) => {
                self.method_scan(site, &stream, (a, Some(a + 2), a), None, miss)?;
            }
        }
        self.or(miss, ordinary)
    }

    fn method_scan(
        &mut self, site: u32, stream: &Stream, (function, initial, a): (u32, Option<u32>, u32),
        literal: Option<&[Capture]>, miss: Block,
    ) -> Result<(), String> {
        let Operation::Method(id) = stream.op else { return Err("a non-method scan".into()) };
        let native = self.has_tag(function, abi::NATIVE);
        self.check(native, miss);
        let method = self.bits(MemKind::I64, function);
        let want = self.b.iconst(Type::I64, (abi::NATIVE_METHOD | id as u64) as i64);
        let matches = self.b.icmp(IntCC::Eq, method, want);
        self.check(matches, miss);
        if matches!(id, Intrinsic::ListSome | Intrinsic::ListEvery) {
            let seed = self.int(u32::from(id == Intrinsic::ListEvery));
            let (_, value) = self.scan(SCAN + site, stream, seed, literal, miss)?;
            self.store_flag(a, value)?;
        } else if matches!(id, Intrinsic::ListFind | Intrinsic::ListFindLast) {
            if borrowed_items(stream) {
                // Return the address of the matching live word or a real
                // NIL constant. Copy it while the receiver still owns it.
                let nil = self.build.pool.add(&Const::Nil);
                let seed = borrowed::constant_at(&mut self.b, self.ctx, nil);
                let (_, word) = self.scan(SCAN + site, stream, seed, literal, miss)?;
                return self.read_slot(a, word, None, Some(miss));
            }
            let seed = self.b.f64const(0.0);
            let (status, value) = self.scan(SCAN + site, stream, seed, literal, miss)?;
            // A miss in the predicate retries the original call.
            // An exhausted search is a successful undefined result.
            let ok = self.b.unary(UnaryOp::Eqz, status);
            let (number, nil) = (self.int(abi::NUM), self.int(abi::NIL));
            let tag = self.b.select(ok, number, nil);
            self.replace(a)?;
            self.put(a, tag, MemKind::F64, value);
            self.known.remove(&a);
        } else {
            let r = initial.ok_or("a fold without a seed")?;
            let number = self.has_tag(r, abi::NUM);
            self.check(number, miss);
            let seed = self.bits(MemKind::F64, r);
            let (_, value) = self.scan(SCAN + site, stream, seed, literal, miss)?;
            self.store(a, abi::NUM, MemKind::F64, value)?;
        }
        Ok(())
    }

    /// The successful edge neither creates a callable nor moves an
    /// owner until every predicate and identity check has succeeded.
    pub(super) fn projected_scan(&mut self, plan: &Projection) -> Result<(), String> {
        let site = self.build.call_site(self.unit, plan.call);
        if !(1..(1 << 20)).contains(&site) { return Ok(()); }
        let Op::Closure { captures, .. } = &self.f.code[self.pc].op else {
            return Err("a projected callback without a closure".into());
        };
        let mut stream = self.streams[&plan.call].clone();
        stream.on = plan.on;
        let miss = self.b.create_block();
        self.method_scan(site, &stream, (plan.function, plan.seed, plan.result), Some(captures), miss)?;
        self.release_entering(&plan.dead)?;
        let next = self.at(plan.call + 1)?;
        self.b.jump(next, &[]);
        self.b.switch_to_block(miss);
        self.known.clear();
        Ok(())
    }

    /// The complete dense array must be readable through the direct
    /// view. Reject sparse or overridden elements as soon as one is
    /// actually visited. Untouched elements after a short circuit do
    /// not require any check.
    fn method_span(&mut self, r: u32, miss: Block) -> (Value, Value, Value) {
        use std::mem::offset_of;
        let view = self.view(r, miss);
        self.even(view, true, miss);
        let list = bare_items(&mut self.b, view);
        let [dense, typed, ready] = std::array::from_fn(|_| self.b.create_block());
        let addr = self.b.append_block_param(ready, Type::I64);
        let len = self.b.append_block_param(ready, Type::I64);
        let code = self.b.append_block_param(ready, Type::I32);
        self.b.brif(list, dense, &[], typed, &[]);
        self.b.switch_to_block(dense);
        let count = self.b.load(MemKind::I64U32, view, offset_of!(abi::Direct, count) as i32);
        let readable = self.b.load(MemKind::I64U32, view, offset_of!(abi::Direct, readable) as i32);
        let one = self.b.iconst(Type::I64, 1);
        let expected = self.b.binary(Bin::Iadd, readable, one);
        let complete = self.b.icmp(IntCC::Eq, count, expected);
        self.check(complete, miss);
        let start = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32);
        let words = self.b.iconst(Type::I32, WORDS);
        self.b.jump(ready, &[start, readable, words]);
        self.b.switch_to_block(typed);
        if self.build.packed {
            let view = self.packed_parameter(r, miss);
            let (start, count, kind) = self.scan_span(view, miss);
            self.b.jump(ready, &[start, count, kind]);
        } else {
            self.b.jump(miss, &[]);
        }
        self.b.switch_to_block(ready);
        (addr, len, code)
    }

    /// Keep the helper independent of caller size. A borrowed input
    /// also needs the context for the original lookup caches.
    fn scan(
        &mut self, id: u32, stream: &Stream, seed: Value, literal: Option<&[Capture]>, miss: Block,
    ) -> Result<(Value, Value), String> {
        let mut captures = Vec::new();
        for (cb, _) in &stream.steps { self.scan_captures(cb, &mut captures, literal, miss)?; }
        let (start, count, kind) = if matches!(stream.op, Operation::Method(_))
            && self.rules.has(Rules::LIVE_CALLBACK_ITEMS) {
            self.method_span(stream.on, miss)
        } else {
            let view = self.packed_parameter(stream.on, miss);
            self.scan_span(view, miss)
        };
        let mut args = vec![start, count, kind, seed];
        args.extend(captures);
        let ty = self.b.func.value_type(seed);
        let params = args.iter().map(|&v| self.b.func.value_type(v)).collect();
        let sig = Signature::new(params, vec![Type::I32, ty]);
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, sig, |build, sig| {
            let mut f = Function::new("scan", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_scan(&mut b, stream, ty);
            b.finish();
            build.module.define_local(id, &f, &[0], &[], 0, true)
        })?;
        let out = self.b.call_fn(helper, &args);
        let failed = self.int(1);
        let ok = self.b.icmp(IntCC::Ne, out[0], failed);
        self.check(ok, miss);
        Ok((out[0], out[1]))
    }
}

/// Each callback has an acyclic numeric call graph. A miss can discard
/// the entire private accumulator and resume at the original call.
fn emit_scan(b: &mut FunctionBuilder<'_>, stream: &Stream, ty: Type) {
    let entry = b.create_entry_block();
    let params = b.block_params(entry).to_vec();
    let (start, count, kind, seed) = (params[0], params[1], params[2], params[3]);
    let backwards = matches!(stream.op, Operation::Method(Intrinsic::ListReduceRight | Intrinsic::ListFindLast));
    let search = matches!(stream.op, Operation::Method(Intrinsic::ListFind | Intrinsic::ListFindLast));
    let reduce = matches!(stream.op, Operation::Method(Intrinsic::ListReduce | Intrinsic::ListReduceRight));
    let test = match stream.op {
        Operation::Method(Intrinsic::ListEvery) => Some(false),
        Operation::Method(Intrinsic::ListSome) => Some(true),
        _ => None,
    };
    let [head, body, done, miss] = std::array::from_fn(|_| b.create_block());
    let i = b.append_block_param(head, Type::I64);
    let acc = b.append_block_param(head, ty);
    let result = b.append_block_param(done, ty);
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);
    let depth = b.iconst(Type::I32, i64::from(twin::DEPTH));
    let ok = b.iconst(Type::I32, 0);
    let failed = b.iconst(Type::I32, 1);
    b.jump(head, &[zero, seed]);
    b.switch_to_block(miss);
    b.ret(&[failed, seed]);
    b.switch_to_block(done);
    b.ret(&[ok, result]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, i, count);
    if search {
        let empty = b.create_block();
        b.brif(more, body, &[], empty, &[]);
        b.switch_to_block(empty);
        let absent = b.iconst(Type::I32, ABSENT);
        b.ret(&[absent, seed]);
    } else {
        b.brif(more, body, &[], done, &[acc]);
    }
    b.switch_to_block(body);
    let next = b.binary(Bin::Iadd, i, one);
    let index = if backwards { b.binary(Bin::Isub, count, next) } else { i };
    let item_word = |b: &mut FunctionBuilder<'_>| {
        let stride = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
        let offset = b.binary(Bin::Imul, stride, index);
        b.binary(Bin::Iadd, start, offset)
    };
    let mut value = if borrowed_items(stream) {
        let code = b.iconst(Type::I32, WORDS);
        let words = b.icmp(IntCC::Eq, kind, code);
        b.guard(words, miss);
        let word = item_word(b);
        borrowed::present(b, word, miss);
        word
    } else if matches!(stream.op, Operation::Method(_)) {
        let [list, packed, ready] = std::array::from_fn(|_| b.create_block());
        let item = b.append_block_param(ready, Type::F64);
        let code = b.iconst(Type::I32, WORDS);
        let words = b.icmp(IntCC::Eq, kind, code);
        b.brif(words, list, &[], packed, &[]);
        b.switch_to_block(list);
        // index is below the exact readable count from method_span.
        let word = item_word(b);
        let number = borrowed::number(b, word, miss);
        b.jump(ready, &[number]);
        b.switch_to_block(packed);
        let number = typed::read_element(b, start, kind, index, miss);
        b.jump(ready, &[number]);
        b.switch_to_block(ready);
        item
    } else {
        typed::read_element(b, start, kind, index, miss)
    };
    let mut captures = &params[4..];
    let mut refs = Refs::new();
    let mut selected = None;
    for (cb, keep) in &stream.steps {
        let mut args = vec![depth];
        if needs_context(cb) {
            args.push(captures[0]);
            captures = &captures[1..];
        }
        if reduce { args.push(acc); }
        args.push(value);
        let (cell, rest) = captures.split_at(cb.captures.len());
        captures = rest;
        args.extend_from_slice(cell);
        let function = *refs.entry(cb.id).or_insert_with(|| {
            let inputs = (0..cb.arity).map(|_| cb.item).chain(cb.captures.iter().map(twin::Input::kind));
            b.func.import_function(twin::signature(inputs, cb.result), cb.id)
        });
        let out = b.call_fn(function, &args);
        let valid = b.unary(UnaryOp::Eqz, out[0]);
        b.guard(valid, miss);
        if search {
            b.brif(out[1], done, &[value], head, &[next, acc]);
            return;
        }
        if let Some(stop) = test {
            let end = if stop { out[1] } else { b.unary(UnaryOp::Eqz, out[1]) };
            b.brif(end, done, &[out[1]], head, &[next, acc]);
            return;
        }
        if cb.result == Kind::Bool {
            let pass = if *keep { out[1] } else { b.unary(UnaryOp::Eqz, out[1]) };
            selected = Some(selected.map_or(pass, |prev| b.binary(Bin::Band, prev, pass)));
        } else {
            value = out[1];
        }
    }
    if let Operation::Produce { op, .. } = stream.op { value = b.binary(op, acc, value); }
    // A discarded element preserves even the sign of a zero accumulator.
    // Substituting a neutral operand for that element can change its bits.
    if let Some(pass) = selected { value = b.select(pass, value, acc); }
    b.jump(head, &[next, value]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc};
    use Type::{F64, I32, I64};

    struct Scan { data: BufferEnv, seen: Vec<f64>, miss: Option<usize> }

    impl Env for Scan {
        fn load(&mut self, a: u64, n: u32) -> u64 { self.data.load(a, n) }
        fn store(&mut self, _: u64, _: u32, _: u64) { panic!("a scan must only read") }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!(args[0], u64::from(twin::DEPTH));
            if f.id == 3 {
                assert_eq!(args[1], 0x500);
                self.seen.push(args[2] as f64);
                return Ok(vec![u64::from(self.miss == Some(self.seen.len())), u64::from(args[2] == 32)]);
            }
            let x = f64::from_bits(args[1]);
            let y = f64::from_bits(args[2]);
            self.seen.push(if f.id == 1 { y } else { x });
            let fail = self.miss == Some(self.seen.len());
            let n = match f.id {
                1 => (x * 10.0 + y).to_bits(),
                2 => u64::from(x > y),
                _ => unreachable!(),
            };
            Ok(vec![u64::from(fail), n])
        }
    }

    fn scan(op: Operation, data: &[u8], seed: u64, miss: Option<usize>) -> (Vec<u64>, Vec<f64>) {
        scan_data(op, data, data.len(), abi::ELEM_U8, seed, miss)
    }

    fn scan_data(op: Operation, data: &[u8], n: usize, code: u32, seed: u64, miss: Option<usize>) -> (Vec<u64>, Vec<f64>) {
        let reduce = matches!(op, Operation::Method(Intrinsic::ListReduceRight));
        let ty = if matches!(op, Operation::Method(Intrinsic::ListSome)) { I32 } else { F64 };
        let mut params = vec![I64, I64, I32, ty];
        let mut args = vec![0, n as u64, u64::from(code), seed];
        let cb = if reduce {
            Callback { reg: 0, unit: 1, id: 1, arity: 2, item: Kind::Num, captures: vec![], children: vec![], library: vec![], result: Kind::Num }
        } else {
            params.push(F64);
            args.push(2.0f64.to_bits());
            Callback { reg: 0, unit: 2, id: 2, arity: 1, item: Kind::Num, captures: vec![
                twin::Input::Capture { child: None, index: 0, by_value: false, kind: Kind::Num },
            ], children: vec![], library: vec![], result: Kind::Bool }
        };
        let mut f = Function::new("scan", Signature::new(params, vec![I32, ty]));
        let mut b = FunctionBuilder::new(&mut f);
        emit_scan(&mut b, &Stream { op, on: 0, steps: vec![(cb, true)] }, ty);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Scan { data: BufferEnv { mem: data.to_vec() }, seen: Vec::new(), miss };
        (run(&f, &mut env, &args).unwrap(), env.seen)
    }

    #[test]
    fn only_a_private_callback_feeding_the_exact_argument_can_be_skipped() {
        for (escaped, replaced) in [(false, false), (true, false), (false, true)] {
            let mut f = ir::Builder::new("probe", 3);
            let fresh = f.regs(4);
            f.emit(Op::Closure { dst: fresh, function: 1, captures: vec![Capture::Reg(2)] });
            f.copy(fresh + 1, 0);
            f.copy(fresh + 2, 1);
            f.copy(fresh + 3, if replaced { 2 } else { fresh });
            f.emit(Op::Call {
                callee: fresh + 2, receiver: Some(fresh + 1), args: Args::one(fresh + 3),
                results: Results::one(fresh + 2),
            });
            f.ret([if escaped { fresh } else { fresh + 2 }]);
            let f = f.finish().unwrap();
            let ends = ir::live::Ends::of(&f);
            assert!(projection(&f, 4, &ends, 2).is_none());
            let site = projection(&f, 4, &ends, 1);
            if escaped || replaced {
                assert!(site.is_none());
            } else {
                let (pc, plan) = site.unwrap();
                assert_eq!((pc, plan.on, plan.function), (0, 0, 1));
                assert_eq!(plan.dead, [fresh as u32, fresh as u32 + 1, fresh as u32 + 3]);
            }
        }
    }

    #[test]
    fn projections_follow_aliases_and_reject_a_callback_reused_as_the_receiver() {
        for alias in [false, true] {
            let mut f = ir::Builder::new("probe", 3);
            let r = f.regs(4);
            f.emit(Op::Closure { dst: r + 2, function: 1, captures: vec![] });
            f.copy(r + 3, 2);
            f.copy(r, if alias { r + 2 } else { r + 3 });
            f.copy(r + 1, 1);
            f.emit(Op::Call {
                callee: r + 1, receiver: Some(r),
                args: Args { regs: vec![r + 2, r + 3], open: false },
                results: Results::one(r + 1),
            });
            f.ret([r + 1]);
            let f = f.finish().unwrap();
            let ends = ir::live::Ends::of(&f);
            let site = projection(&f, 4, &ends, 1);
            if alias {
                assert!(site.is_none());
            } else {
                let (_, plan) = site.unwrap();
                assert_eq!((plan.on, plan.seed), (2, Some(2)));
            }
        }
    }

    #[test]
    fn list_search_returns_the_element_or_nil_and_visits_only_the_required_prefix() {
        let mut data = BufferEnv { mem: vec![0; 4 * abi::WORD_BYTES as usize] };
        for (i, n) in [1.0f64, 3.0, 5.0, 6.0].into_iter().enumerate() {
            let at = i as u64 * u64::from(abi::WORD_BYTES);
            data.store(at + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::NUM));
            data.store(at + u64::from(abi::BITS_OFFSET), 8, n.to_bits());
        }
        let find = |d: &BufferEnv, n, id| scan_data(Operation::Method(id), &d.mem, n, WORDS as u32, 0, None);
        assert_eq!(find(&data, 1, Intrinsic::ListFind), (vec![ABSENT as u64, 0], vec![1.]));
        assert_eq!(find(&data, 4, Intrinsic::ListFindLast), (vec![0, 6.0f64.to_bits()], vec![6.]));
        let at = 2 * u64::from(abi::WORD_BYTES);
        data.store(at + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::HOLE));
        assert_eq!(find(&data, 4, Intrinsic::ListFind), (vec![0, 3.0f64.to_bits()], vec![1., 3.]));
        assert_eq!(find(&data, 3, Intrinsic::ListFindLast), (vec![1, 0], vec![]));
        assert_eq!(scan(Operation::Method(Intrinsic::ListFind), &[0, 2, 4], 0, None),
            (vec![0, 4.0f64.to_bits()], vec![0., 2., 4.]));
    }

    #[test]
    fn borrowed_search_keeps_the_live_element_and_retries_before_returning_a_hole() {
        let cb = Callback { reg: 0, unit: 3, id: 3, arity: 1, item: Kind::KeyWord,
            captures: vec![], children: vec![], library: vec![], result: Kind::Bool };
        let stream = Stream { op: Operation::Method(Intrinsic::ListFind), on: 0, steps: vec![(cb, true)] };
        let mut f = Function::new("search", Signature::new(vec![I64, I64, I32, I64, I64], vec![I32, I64]));
        let mut b = FunctionBuilder::new(&mut f);
        emit_scan(&mut b, &stream, I64);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let search = |tags: &[u32], kind: u32, miss| {
            let mut env = Scan { data: BufferEnv { mem: vec![0; 96] }, seen: Vec::new(), miss };
            for (i, &tag) in tags.iter().enumerate() {
                env.data.store((i as u64 + 1) * u64::from(abi::WORD_BYTES), 4, u64::from(tag));
            }
            let out = run(&f, &mut env, &[16, tags.len() as u64, u64::from(kind), 80, 0x500]).unwrap();
            (out, env.seen)
        };
        let keys = [abi::SHORT, abi::TEXT, abi::HOLE];
        assert_eq!(search(&keys, WORDS as u32, None), (vec![0, 32], vec![16., 32.]));
        assert_eq!(search(&keys[..1], WORDS as u32, None), (vec![ABSENT as u64, 80], vec![16.]));
        assert_eq!(search(&keys, WORDS as u32, Some(2)), (vec![1, 80], vec![16., 32.]));
        assert_eq!(search(&[abi::HOLE], WORDS as u32, None), (vec![1, 80], vec![]));
        assert_eq!(search(&keys, abi::ELEM_U8, None), (vec![1, 80], vec![]));
    }

    #[test]
    fn independent_scan_preserves_order_short_circuit_and_the_seed_on_a_miss() {
        let reduce = Operation::Method(Intrinsic::ListReduceRight);
        let seed = 8.0f64.to_bits();
        let data = [1, 3, 5];
        assert_eq!(scan(reduce.clone(), &data, seed, None), (vec![0, 8531.0f64.to_bits()], vec![5., 3., 1.]));
        assert_eq!(scan(reduce.clone(), &data, seed, Some(2)), (vec![1, seed], vec![5., 3.]));
        assert_eq!(scan(reduce, &[], seed, None), (vec![0, seed], vec![]));
        let some = Operation::Method(Intrinsic::ListSome);
        assert_eq!(scan(some, &data, 0, None), (vec![0, 1], vec![1., 3.]));
        let filter = Operation::Produce { unit: 0, seed: -0.0, op: Bin::Fadd };
        let sign = (-0.0f64).to_bits();
        assert_eq!(scan(filter, &[1, 2], sign, None), (vec![0, sign], vec![1., 2.]));
    }
}
