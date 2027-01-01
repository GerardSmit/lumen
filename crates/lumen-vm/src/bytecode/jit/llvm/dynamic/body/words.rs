//! Moving a readable value from a guarded slot to a register. Keep the
//! scalar copy and retains into empty slots inline. Share the slower path
//! when a previous owner may need to be released.
use super::{abi, copy_word, direct, Build, Intrinsic, Lower, Refs, Service};
use super::super::regions::load_length;
use crate::aot_abi;
use crate::bytecode::{jit::emit, CmpOp};
use lumen_codegen::{
    BinaryOp as Bin, Block, ConvOp, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value,
};

pub(super) const COPY: u32 = super::super::helpers::COPY_WORD;
const CLEAR: u32 = super::super::helpers::CLEAR_WORDS;
pub(super) const REPLACE: u32 = super::super::helpers::REPLACE_WORD;
const GROUP: u32 = 4;

fn vacate_signature() -> Signature { Signature::new(vec![Type::I64], vec![Type::I32]) }

/// Return one when the caller must handle the last owner. The slot is
/// unchanged on that edge, whether the caller clears it or exits.
fn emit_vacate(b: &mut FunctionBuilder<'_>) {
    let entry = b.create_entry_block();
    let slot = b.block_params(entry)[0];
    let (done, last) = (b.create_block(), b.create_block());
    direct::vacate(b, slot, done, last);
    for (block, flag) in [(done, 0), (last, 1)] {
        b.switch_to_block(block);
        let v = b.iconst(Type::I32, flag);
        b.ret(&[v]);
    }
}

fn clear_signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32, I32], vec![])
}

fn replace_signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I32], vec![])
}

/// Only reference tags have a bit at or above REF. Read the actual slots,
/// independently of any instruction's inferred types.
pub(super) fn any_counted(b: &mut FunctionBuilder<'_>, base: Value, regs: impl Iterator<Item = u32>) -> Value {
    let mut tags = b.iconst(Type::I32, 0);
    for r in regs {
        let tag = b.load(MemKind::I32, base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32);
        tags = b.binary(Bin::Bor, tags, tag);
    }
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    b.icmp(IntCC::Uge, tags, reference)
}

/// A shortcut can skip overwrites only when they cannot release owners.
pub(in super::super) fn guard_unowned(b: &mut FunctionBuilder<'_>, base: Value, regs: Vec<u32>, miss: Block) {
    if regs.is_empty() { return; }
    let any = any_counted(b, base, regs.into_iter());
    let clear = b.create_block();
    b.brif(any, miss, &[], clear, &[]);
    b.switch_to_block(clear);
}

fn cell(b: &mut FunctionBuilder<'_>, regs: Value, index: Value) -> Value {
    let wide = b.convert(ConvOp::Uext, Type::I64, index);
    b.scaled_addr(regs, wide, i64::from(abi::WORD_BYTES))
}

/// The caller immediately writes a complete word. No other service may
/// run between releasing this owner and overwriting the old slot.
fn emit_replace(b: &mut FunctionBuilder<'_>, clear: FuncRef) {
    let entry = b.create_entry_block();
    let [ctx, regs, index] = b.block_params(entry) else { unreachable!() };
    let (ctx, regs, index) = (*ctx, *regs, *index);
    let at = cell(b, regs, index);
    direct::release(b, clear, ctx, regs, index, at);
    b.ret(&[]);
}

/// Disjoint spans of dirty words in release order. Never bridge a hole:
/// the slot can belong to a different part of the activation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Span {
    Release(u32),
    Zero(u32, u32),
    Scan(u32, u32),
}

/// Bound emitted code, not the size of the activation. A scan is one
/// call, a single release has two tests, a decrement and a cold call.
pub(super) fn cost(plan: &[Span]) -> usize {
    plan.iter().map(|&span| match span {
        Span::Release(_) => 12,
        Span::Zero(first, end) => (end - first) as usize,
        Span::Scan(..) => 4,
    }).sum()
}

/// Split at clean gaps and whole groups of known scalars. A couple of
/// isolated owners cost less inline than a call and a short counted loop.
/// With three or more nearby candidates, share the scan and its cold paths.
pub(super) fn plan(mut words: &[(u32, bool)]) -> Vec<Span> {
    let mut out = Vec::new();
    while let Some(&(first, held)) = words.first() {
        let mut count = 1;
        if held {
            let mut owners = 1;
            for (i, &(r, owner)) in words.iter().enumerate().skip(1) {
                if r != first + i as u32 || i - count >= GROUP as usize { break; }
                if owner {
                    count = i + 1;
                    owners += 1;
                }
            }
            if owners >= 3 {
                out.push(Span::Scan(first, first + count as u32));
            } else {
                out.push(Span::Release(first));
                count = 1;
            }
        } else {
            while words.get(count) == Some(&(first + count as u32, false)) { count += 1; }
            out.push(Span::Zero(first, first + count as u32));
        }
        words = &words[count..];
    }
    out
}

fn zero_words(b: &mut FunctionBuilder<'_>, regs: Value, mut first: u32, end: u32) {
    while first < end {
        let n = (end - first).min(u32::from(u8::MAX) / abi::WORD_BYTES);
        b.copy_words(regs, (first * abi::WORD_BYTES) as i32, None, (n * abi::WORD_BYTES) as u8);
        first += n;
    }
}

/// A shared owner must be gone from the frame before the next
/// last-owner service. Dirty scalar slots need a store but no read.
fn emit_exit(
    b: &mut FunctionBuilder<'_>, clear: FuncRef, scan: Option<FuncRef>, ctx: Value, regs: Value, plan: &[Span],
) {
    for &span in plan {
        match span {
            Span::Release(r) => {
                let index = b.iconst(Type::I32, i64::from(r));
                let at = cell(b, regs, index);
                direct::release(b, clear, ctx, regs, index, at);
                b.copy_words(at, 0, None, abi::WORD_BYTES as u8);
            }
            Span::Zero(first, end) => zero_words(b, regs, first, end),
            Span::Scan(first, end) => {
                let from = b.iconst(Type::I32, i64::from(first));
                let to = b.iconst(Type::I32, i64::from(end));
                b.call_fn(scan.expect("range helper for dense exit"), &[ctx, regs, from, to]);
            }
        }
    }
}

/// Clear [first, end) in register order. Plain groups can become packed
/// zero stores. In a mixed group re-read each slot at its turn, including
/// after a last-owner call. No group load reaches beyond the frame.
fn emit_clear(b: &mut FunctionBuilder<'_>, clear: FuncRef) {
    let entry = b.create_entry_block();
    let [ctx, regs, first, end] = b.block_params(entry) else { unreachable!() };
    let (ctx, regs, first, end) = (*ctx, *regs, *first, *end);
    let [head, group, plain, mixed, tail, step, done] = std::array::from_fn(|_| b.create_block());
    let from = b.append_block_param(head, Type::I32);
    let index = b.append_block_param(step, Type::I32);
    let more = b.icmp(IntCC::Ult, first, end);
    b.brif(more, head, &[first], done, &[]);
    b.switch_to_block(head);
    let width = b.iconst(Type::I32, i64::from(GROUP));
    let left = b.binary(Bin::Isub, end, from);
    let full = b.icmp(IntCC::Uge, left, width);
    b.brif(full, group, &[], tail, &[]);
    b.switch_to_block(group);
    let after = b.binary(Bin::Iadd, from, width);
    let base = cell(b, regs, from);
    let counted = any_counted(b, base, 0..GROUP);
    b.brif(counted, mixed, &[], plain, &[]);
    b.switch_to_block(plain);
    b.copy_words(base, 0, None, (GROUP * abi::WORD_BYTES) as u8);
    b.jump(head, &[after]);
    // Unroll only in this shared helper. No per-word loop or stop
    // comparison on a full group, even when it contains an owner.
    b.switch_to_block(mixed);
    for r in 0..GROUP {
        let delta = b.iconst(Type::I32, i64::from(r));
        let index = b.binary(Bin::Iadd, from, delta);
        let at = cell(b, regs, index);
        direct::release(b, clear, ctx, regs, index, at);
        b.copy_words(at, 0, None, abi::WORD_BYTES as u8);
    }
    b.jump(head, &[after]);
    b.switch_to_block(tail);
    let more = b.icmp(IntCC::Ult, from, end);
    b.brif(more, step, &[from], done, &[]);
    b.switch_to_block(step);
    let at = cell(b, regs, index);
    direct::release(b, clear, ctx, regs, index, at);
    b.copy_words(at, 0, None, abi::WORD_BYTES as u8);
    let one = b.iconst(Type::I32, 1);
    let next = b.binary(Bin::Iadd, index, one);
    let more = b.icmp(IntCC::Ult, next, end);
    b.brif(more, step, &[next], done, &[]);
    b.switch_to_block(done);
    b.ret(&[]);
}

fn signature() -> Signature {
    use Type::{I32, I64};
    Signature::new(vec![I64, I64, I64, I32], vec![])
}

/// Read the entire word, including its name hint, and take ownership
/// exactly once. Immediate payloads need no access through their bits.
pub(super) fn retained(b: &mut FunctionBuilder<'_>, src: Value, tag: Value) -> (Value, Value) {
    let head = b.load_halves(src, abi::TAG_OFFSET as i32);
    let bits = b.load(MemKind::I64, src, abi::BITS_OFFSET as i32);
    direct::retain(b, tag, bits);
    (head, bits)
}

/// The caller has proved that the vector contains this position or
/// has reserved it for a new element.
pub(in super::super) fn element_at(b: &mut FunctionBuilder<'_>, view: Value, at: Value) -> Value {
    let data = b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, data) as i32);
    b.scaled_addr(data, at, i64::from(abi::WORD_BYTES))
}

/// Replace the word at `dst`, which is no register, with a copy of register `src`, which lies at `from` and has this
/// `tag`, or with the word itself when the register `gives` it. Neither is a hole. Where the old word is the last owner of an object the
/// register has it while that object goes, which is after the new value is in its place.
pub(super) fn replace(
    b: &mut FunctionBuilder<'_>, drop: FuncRef, (ctx, regs, src): (Value, Value, Value), (from, tag): (Value, Value), dst: Value, gives: bool,
) {
    let fill = |b: &mut FunctionBuilder<'_>| if gives { copy_word(b, from, 0, dst, 0) } else { copy_into(b, from, tag, dst) };
    let [ready, last, done] = std::array::from_fn(|_| b.create_block());
    direct::vacate(b, dst, ready, last);
    b.switch_to_block(ready);
    fill(b);
    if gives { b.copy_words(from, 0, None, abi::WORD_BYTES as u8); }
    b.jump(done, &[]);
    b.switch_to_block(last);
    let halves = [abi::TAG_OFFSET as i32, abi::BITS_OFFSET as i32];
    let old = halves.map(|half| b.load(MemKind::I64, dst, half));
    fill(b);
    let own = if gives { [b.iconst(Type::I64, 0); 2] } else { halves.map(|half| b.load(MemKind::I64, from, half)) };
    for (half, old) in halves.into_iter().zip(old) { b.store(MemKind::I64, from, old, half); }
    b.call_fn(drop, &[ctx, regs, src]);
    for (half, own) in halves.into_iter().zip(own) { b.store(MemKind::I64, from, own, half); }
    b.jump(done, &[]);
    b.switch_to_block(done);
}

pub(super) fn copy_into(b: &mut FunctionBuilder<'_>, src: Value, tag: Value, dst: Value) {
    let (head, bits) = retained(b, src, tag);
    b.store_halves(dst, head, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, dst, bits, abi::BITS_OFFSET as i32);
}

/// No last-owner service is possible for a vacant destination. Keep
/// that guarantee even if its old bits are not meaningful.
fn emit_copy_empty(f: &mut Function) {
    let mut b = FunctionBuilder::new(f);
    let entry = b.create_entry_block();
    let &[src, dst] = b.block_params(entry) else { unreachable!() };
    let tag = b.load(MemKind::I32, src, abi::TAG_OFFSET as i32);
    copy_into(&mut b, src, tag, dst);
    b.ret(&[]);
    b.finish();
}

fn empty_signature() -> Signature { Signature::new(vec![Type::I64; 2], vec![]) }

/// Transfer the last use of a frame word to a distinct, uninitialized
/// element. No exit or release may intervene before the length store.
pub(super) fn give_into(b: &mut FunctionBuilder<'_>, src: Value, dst: Value) {
    copy_word(b, src, 0, dst, 0);
    b.copy_words(src, 0, None, abi::WORD_BYTES as u8);
}

/// Where the open list that has its elements at `storage` has the one at `at`.
pub(in super::super) fn item_at(b: &mut FunctionBuilder<'_>, storage: Value, at: Value) -> Value {
    let data = b.load(MemKind::I64, storage, 0);
    b.scaled_addr(data, at, i64::from(abi::WORD_BYTES))
}

/// Put a copy of the word at `src` behind the `at` elements of the open list that has them at `storage`. All checks
/// precede this point. Answers with the new length.
pub(in super::super) fn append_word(b: &mut FunctionBuilder<'_>, storage: Value, at: Value, src: Value, tag: Value) -> Value {
    let dst = item_at(b, storage, at);
    copy_into(b, src, tag, dst);
    let one = b.iconst(Type::I64, 1);
    let next = b.binary(Bin::Iadd, at, one);
    set_length(b, storage, next);
    next
}

/// The open list that has its elements at `storage` has `next` of them now.
pub(in super::super) fn set_length(b: &mut FunctionBuilder<'_>, storage: Value, next: Value) {
    b.store(MemKind::I64, storage, next, abi::LIST_LENGTH_OFFSET);
}

/// Publish one initialized word of a table with this view, which keeps its count at the address `length`, and advance
/// every exposed bound. All capacity, mutability, source and language checks precede this point.
pub(super) fn append_shown(b: &mut FunctionBuilder<'_>, view: Value, at: Value, length: Value, src: Value, tag: Value) {
    use std::mem::offset_of;
    let dst = element_at(b, view, at);
    copy_into(b, src, tag, dst);
    let one = b.iconst(Type::I64, 1);
    let next = b.binary(Bin::Iadd, at, one);
    b.store(MemKind::I64, length, next, 0);
    let bound = b.convert(ConvOp::Wrap, Type::I32, next);
    b.store(MemKind::I32, view, bound, offset_of!(abi::Direct, readable) as i32);
    b.store(MemKind::I32, view, bound, offset_of!(abi::Direct, writable) as i32);
    let one = b.iconst(Type::I32, 1);
    let count = b.binary(Bin::Iadd, bound, one);
    b.store(MemKind::I32, view, count, offset_of!(abi::Direct, count) as i32);
}

/// Take an owner of the source before releasing the destination. The source
/// can be a field of the very object that the release destroys. Never read
/// the slot or its owner after that release.
fn emit_copy(b: &mut FunctionBuilder<'_>, clear: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry);
    let (ctx, regs, src, index) = (p[0], p[1], p[2], p[3]);
    let tag = b.load(MemKind::I32, src, abi::TAG_OFFSET as i32);
    let (head, bits) = retained(b, src, tag);
    let dst = cell(b, regs, index);
    direct::release(b, clear, ctx, regs, index, dst);
    b.store_halves(dst, head, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, dst, bits, abi::BITS_OFFSET as i32);
    b.ret(&[]);
}

fn cleanup_function(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, range: bool) -> Result<FuncRef, String> {
    let (id, name, sig) = if range {
        (CLEAR, "clear_words", clear_signature())
    } else {
        (REPLACE, "replace_word", replace_signature())
    };
    build.reference(b, refs, id, sig, |build, sig| {
        let mut f = Function::new(name, sig.clone());
        let mut body = FunctionBuilder::new(&mut f);
        let clear = build.service(&mut body, &mut Refs::new(), Service::Clear)?;
        if range { emit_clear(&mut body, clear); } else { emit_replace(&mut body, clear); }
        body.finish();
        build.module.define_local(id, &f, &[0, 1], &[], 0, true)
    })
}

/// What takes one owner from the reference in a register, for the rules that were recorded last.
pub(super) fn drop_function(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    cleanup_function(build, b, refs, false)
}

impl Lower<'_, '_, '_> {
    /// Keep a plain slot cheap in loops. Large bodies share the full
    /// ownership check without moving the caller's last-owner action.
    pub(super) fn vacate_slot(&mut self, slot: Value, done: Block, last: Block) -> Result<(), String> {
        if !self.frugal() {
            direct::vacate(&mut self.b, slot, done, last);
            return Ok(());
        }
        if self.in_loop() {
            let tag = self.b.load(MemKind::I32, slot, abi::TAG_OFFSET as i32);
            let reference = self.int(abi::REF);
            let held = self.b.icmp(IntCC::Uge, tag, reference);
            self.b.guard(held, done);
        }
        let id = super::super::helpers::VACATE;
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, vacate_signature(), |build, sig| {
            let mut f = Function::new("vacate", sig.clone());
            let mut b = FunctionBuilder::new(&mut f);
            emit_vacate(&mut b);
            b.finish();
            build.module.define_local(id, &f, &[0], &[], 0, true)
        })?;
        let refused = self.b.call_fn(helper, &[slot])[0];
        self.b.brif(refused, last, &[], done, &[]);
        Ok(())
    }

    fn cleanup_helper(&mut self, range: bool) -> Result<FuncRef, String> {
        cleanup_function(self.build, &mut self.b, &mut self.refs, range)
    }

    pub(super) fn clear_exit(&mut self, plan: &[Span]) -> Result<(), String> {
        // For size, let the VM release owners in order. Preserve clean gaps
        // and use the same zero stores for spans known to contain no owners.
        if self.build.opt == lumen_llvm::Optimization::Size {
            for &span in plan {
                match span {
                    Span::Release(r) => self.cleanup(r, None)?,
                    Span::Scan(first, end) => self.clear_words(first, end)?,
                    Span::Zero(first, end) => zero_words(&mut self.b, self.base, first, end),
                }
            }
            return Ok(());
        }
        // Only uniform functions have a specialized exit.
        let scan = plan.iter().any(|s| matches!(s, Span::Scan(..))).then(|| self.cleanup_helper(true)).transpose()?;
        let clear = self.build.service(&mut self.b, &mut self.refs, Service::Clear)?;
        emit_exit(&mut self.b, clear, scan, self.ctx, self.base, plan);
        Ok(())
    }

    /// With an end, release and zero a range. Without one, the caller
    /// will overwrite the first word on every path immediately afterwards.
    fn cleanup(&mut self, first: u32, end: Option<u32>) -> Result<(), String> {
        if self.build.opt == lumen_llvm::Optimization::Size {
            // Clear takes the inclusive offset of the last word.
            self.raw(Service::Clear, first, end.map_or(0, |to| to - first - 1), 0, 0)?;
            return Ok(());
        }
        self.record_rules()?;
        let helper = self.cleanup_helper(end.is_some())?;
        let from = self.int(first);
        if let Some(end) = end {
            let to = self.int(end);
            self.b.call_fn(helper, &[self.ctx, self.base, from, to]);
        } else {
            self.b.call_fn(helper, &[self.ctx, self.base, from]);
        }
        Ok(())
    }

    /// What takes one owner from the reference in a register, which the caller overwrites after that.
    pub(super) fn drop_word(&mut self) -> Result<FuncRef, String> {
        self.record_rules()?;
        self.cleanup_helper(false)
    }

    pub(super) fn clear_words(&mut self, first: u32, end: u32) -> Result<(), String> {
        if first >= end { return Ok(()); }
        self.cleanup(first, Some(end))
    }

    /// The range is dead on all outgoing edges. Avoid materializing NIL
    /// when a bounded check proves it contains no owners. Keep the usual
    /// rule recording for functions that switch rule sets.
    pub(super) fn discard_words(&mut self, first: u32, end: u32) -> Result<(), String> {
        if first >= end { return Ok(()); }
        if !self.uniform_rules || end - first > GROUP { return self.clear_words(first, end); }
        if end - first == 1 && !self.frugal() { return self.release_word(first); }
        let counted = self.any_counted(first..end);
        let (drop, done) = (self.b.create_block(), self.b.create_block());
        self.b.brif(counted, drop, &[], done, &[]);
        self.b.switch_to_block(drop);
        self.clear_words(first, end)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// The new word is ready. Both paths join immediately before its full
    /// store. A shared old owner needs no intermediate NIL write.
    pub(super) fn replace(&mut self, dst: u32) -> Result<(), String> {
        // The slot of a loan owns nothing.
        if self.overlay.as_mut().is_some_and(|o| o.lent.remove(&dst)) {
            self.known.remove(&dst);
            return Ok(());
        }
        // The shared replacement helper already skips uncounted slots.
        // Leave the caller-side test in loops and small functions.
        if self.cold() && self.build.opt != lumen_llvm::Optimization::Size && !self.known_plain(dst) {
            self.cleanup(dst, None)?;
        } else if let Some(plain) = self.tested_plain(dst) {
            let (drop, done) = (self.b.create_block(), self.b.create_block());
            self.b.brif(plain, done, &[], drop, &[]);
            self.b.switch_to_block(drop);
            if self.frugal() { self.cleanup(dst, None)?; } else { self.let_go(dst, None)?; }
            self.b.jump(done, &[]);
            self.b.switch_to_block(done);
        }
        self.known.remove(&dst);
        Ok(())
    }

    /// Take one owner from the reference in `r`, in the runtime when it is the last one. The word stays, for the
    /// caller to overwrite, or is NIL where control goes to `cleared`.
    fn let_go(&mut self, r: u32, cleared: Option<Block>) -> Result<(), String> {
        let (last, done) = (self.b.create_block(), self.b.create_block());
        let handle = self.bits(MemKind::I64, r);
        direct::drop_shared(&mut self.b, handle, last);
        self.b.jump(done, &[]);
        self.b.switch_to_block(last);
        self.b.mark_cold();
        self.cleanup(r, cleared.map(|_| r + 1))?;
        self.b.jump(cleared.unwrap_or(done), &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// Release what `r` holds and leave NIL in it. This looks at the word itself: where several instructions lead to,
    /// what is known at one of them says nothing.
    pub(super) fn release_word(&mut self, r: u32) -> Result<(), String> {
        let (held, done) = (self.b.create_block(), self.b.create_block());
        let counted = any_counted(&mut self.b, self.base, std::iter::once(r));
        self.b.brif(counted, held, &[], done, &[]);
        self.b.switch_to_block(held);
        self.let_go(r, Some(done))?;
        let zero = self.b.iconst(Type::I64, 0);
        self.put_word(r, zero, zero);
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.remove(&r);
        Ok(())
    }

    /// The word at `at`, with a reference of its own.
    pub(super) fn retained_word(&mut self, at: Value, tag: Value) -> (Value, Value) { retained(&mut self.b, at, tag) }

    /// The caller has proved a slot readable. Check a layout's declared
    /// scalar tag or, for a dynamic lookup, leave holes to the service.
    /// A raw capture copies even an uninitialized word.
    pub(super) fn read_slot(
        &mut self, dst: u32, at: Value, declared: Option<u32>, missing: Option<Block>,
    ) -> Result<(), String> {
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        if let Some(slow) = missing {
            let expected = self.int(declared.unwrap_or(abi::HOLE));
            let cc = if declared.is_some() { IntCC::Eq } else { IntCC::Ne };
            let readable = self.b.icmp(cc, tag, expected);
            self.check(readable, slow);
        }
        let offset = (dst * abi::WORD_BYTES) as i32;
        // A vacant destination needs no release. Keep transfers in loops
        // inline, and share the retain in cold code.
        if self.known_plain(dst) {
            if declared.is_some_and(|t| t < abi::REF) {
                copy_word(&mut self.b, at, 0, self.base, offset);
            } else if self.cold() {
                let id = super::super::helpers::COPY_EMPTY;
                let helper = self.build.reference(&mut self.b, &mut self.refs, id, empty_signature(), |build, sig| {
                    let mut f = Function::new("copy_empty", sig.clone());
                    emit_copy_empty(&mut f);
                    build.module.define_local(id, &f, &[0, 1], &[], 0, true)
                })?;
                let to = super::borrowed::word(&mut self.b, self.base, dst);
                self.b.call_fn(helper, &[at, to]);
            } else {
                let (head, bits) = retained(&mut self.b, at, tag);
                self.put_word(dst, head, bits);
            }
            return Ok(());
        }
        // Both the retain and the release are guarded inside the helper.
        // In cold code the two extra branches and a second copy do not pay.
        if self.cold() {
            self.copy_slot(dst, at)?;
            self.known.clear();
            return Ok(());
        }
        // Either tag at or above REF requires ownership work.
        let old = self.tag(dst);
        let tags = self.b.binary(Bin::Bor, tag, old);
        let reference = self.int(abi::REF);
        let uncounted = self.b.icmp(IntCC::Ult, tags, reference);
        let (quick, counted) = (self.b.create_block(), self.b.create_block());
        self.b.brif(uncounted, quick, &[], counted, &[]);
        self.b.switch_to_block(quick);
        copy_word(&mut self.b, at, 0, self.base, offset);
        if !self.frugal() {
            // The source can be a field of the very object that the destination lets go of.
            let done = self.b.create_block();
            self.b.jump(done, &[]);
            self.b.switch_to_block(counted);
            let (head, bits) = retained(&mut self.b, at, tag);
            self.replace(dst)?;
            self.put_word(dst, head, bits);
            self.b.jump(done, &[]);
            self.b.switch_to_block(done);
            self.known.clear();
            return Ok(());
        }
        self.or(counted, |l| l.copy_slot(dst, at))
    }

    fn copy_slot(&mut self, dst: u32, at: Value) -> Result<(), String> {
        self.record_rules()?;
        let helper = self.build.reference(&mut self.b, &mut self.refs, COPY, signature(), |build, sig| {
            let mut f = Function::new("copy_slot", sig.clone());
            let mut body = FunctionBuilder::new(&mut f);
            let clear = build.service(&mut body, &mut Refs::new(), Service::Clear)?;
            emit_copy(&mut body, clear);
            body.finish();
            build.module.define_local(COPY, &f, &[0, 1, 2], &[], 0, true)
        })?;
        let index = self.int(dst);
        self.b.call_fn(helper, &[self.ctx, self.base, at, index]);
        Ok(())
    }

    /// See [`Intrinsic::TextAddend`]. Texts and numbers are themselves.
    pub(super) fn text_addend(&mut self, dst: u32, src: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::Intrinsic, dst, src, 1, Intrinsic::TextAddend as u32);
        if self.cold() { return ask(self); }
        let slow = self.b.create_block();
        let (short, number, integer, long) =
            (self.has_tag(src, abi::SHORT), self.has_tag(src, abi::NUM), self.has_tag(src, abi::INT), self.has_tag(src, abi::TEXT));
        let aux = self.b.load(MemKind::I32, self.base, (src * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
        let (mask, none) = (self.int(abi::TEXT_SYMBOL), self.int(0));
        let symbol = self.b.binary(Bin::Band, aux, mask);
        let named = self.b.icmp(IntCC::Eq, symbol, none);
        let long = self.b.binary(Bin::Band, long, named);
        let itself = [short, number, integer].into_iter().fold(long, |any, test| self.b.binary(Bin::Bor, any, test));
        self.check(itself, slow);
        self.copy(dst, src)?;
        self.or(slow, ask)
    }

    /// The length of the text in `on` into `dst`, where each of its bytes is a unit. `ask` does the rest.
    pub(super) fn text_length(&mut self, dst: u32, on: u32, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, LEN_OFFSET};
        let units = self.rules.units();
        let bytes = units == aot_abi::BYTES;
        let [no, short, other, long, done] = std::array::from_fn(|_| self.b.create_block());
        let count = self.b.append_block_param(done, Type::I64);
        let (inline, bits) = (self.has_tag(on, abi::SHORT), self.bits(MemKind::I64, on));
        self.b.brif(inline, short, &[], other, &[]);
        self.b.switch_to_block(short);
        let empty = self.b.iconst(Type::I64, (u64::from(units) << 60) as i64);
        let (_, fits) = join_words(&mut self.b, bits, empty, units);
        self.check(fits, no);
        let (top, length) = (self.b.iconst(Type::I64, 56), self.b.iconst(Type::I64, 15));
        let header = self.b.binary(Bin::Ushr, bits, top);
        let n = self.b.binary(Bin::Band, header, length);
        self.b.jump(done, &[n]);
        self.b.switch_to_block(other);
        let text = self.has_tag(on, abi::TEXT);
        self.b.brif(text, long, &[], no, &[]);
        self.b.switch_to_block(long);
        let head = match self.loan(on) { Some((head, _)) => head, None => self.head(on) };
        let half = self.b.iconst(Type::I64, 32);
        let aux = self.b.binary(Bin::Ushr, head, half);
        let aux = self.b.convert(ConvOp::Wrap, Type::I32, aux);
        let (mask, expected) = (self.int(abi::TEXT_MODE | abi::TEXT_SYMBOL), self.int(units));
        let mode = self.b.binary(Bin::Band, aux, mask);
        let plain = self.b.icmp(IntCC::Eq, mode, expected);
        self.check(plain, no);
        if !bytes {
            let cap = self.b.load(MemKind::I32, bits, CAP_OFFSET as i32);
            let (flags, hint) = (self.int(CONS | ASCII_HINT), self.int(ASCII_HINT));
            let form = self.b.binary(Bin::Band, cap, flags);
            let ascii = self.b.icmp(IntCC::Eq, form, hint);
            self.check(ascii, no);
        }
        let n = self.b.load(MemKind::I64U32, bits, LEN_OFFSET as i32);
        self.b.jump(done, &[n]);
        self.b.switch_to_block(done);
        self.count_result(dst, count)?;
        self.or(no, ask)
    }

    /// The whole number in an index register. Integer words, including
    /// INT32, already hold a signed I64. Double words require an exact
    /// conversion. Neither representation implies the other.
    pub(super) fn index_of(&mut self, key: u32, slow: Block) -> Value {
        match self.tag_of(key) {
            Some(abi::INT | abi::INT32) => self.bits(MemKind::I64, key),
            Some(abi::NUM) => {
                let n = self.bits(MemKind::F64, key);
                self.b.index_from_f64(n, Type::I64, slow)
            }
            _ => {
                let (tag, bits) = (self.tag(key), self.bits(MemKind::I64, key));
                index(&mut self.b, tag, bits, slow)
            }
        }
    }
}

/// The payload of the text that the two short texts `x` and `y` of the unit mode `units` give together, and whether
/// it is that: it fits, both have that mode, and no halves of a character can meet.
fn join_words(b: &mut FunctionBuilder<'_>, x: Value, y: Value, units: u32) -> (Value, Value) {
    let (top, length) = (b.iconst(Type::I64, 56), b.iconst(Type::I64, 15));
    let mode = b.iconst(Type::I64, i64::from(units << 4));
    let mut tests = vec![];
    let [m, n] = [x, y].map(|text| {
        let header = b.binary(Bin::Ushr, text, top);
        let n = b.binary(Bin::Band, header, length);
        let held = b.binary(Bin::Isub, header, n);
        tests.push(b.icmp(IntCC::Eq, held, mode));
        n
    });
    let count = b.binary(Bin::Iadd, m, n);
    let most = b.iconst(Type::I64, abi::SHORT_BYTES as i64);
    tests.push(b.icmp(IntCC::Ule, count, most));
    if units != aot_abi::BYTES {
        let (all, high) = (b.binary(Bin::Bor, x, y), b.iconst(Type::I64, 0x0080_8080_8080_8080));
        let (found, zero) = (b.binary(Bin::Band, all, high), b.iconst(Type::I64, 0));
        tests.push(b.icmp(IntCC::Eq, found, zero));
    }
    let bytes = b.iconst(Type::I64, 0x00ff_ffff_ffff_ffff);
    let [first, second] = [x, y].map(|text| b.binary(Bin::Band, text, bytes));
    let width = b.iconst(Type::I64, 8);
    let behind = b.binary(Bin::Imul, m, width);
    let second = b.binary(Bin::Ishl, second, behind);
    let text = b.binary(Bin::Bor, first, second);
    let header = b.binary(Bin::Bor, count, mode);
    let header = b.binary(Bin::Ishl, header, top);
    (b.binary(Bin::Bor, text, header), emit::all(b, &tests))
}

pub(super) fn integer_tag(b: &mut FunctionBuilder<'_>, tag: Value) -> Value {
    let int = b.iconst(Type::I32, i64::from(abi::INT));
    let narrow = b.iconst(Type::I32, i64::from(abi::INT32));
    let wide = b.icmp(IntCC::Eq, tag, int);
    let small = b.icmp(IntCC::Eq, tag, narrow);
    b.binary(Bin::Bor, wide, small)
}

pub(in super::super) fn index(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value, slow: Block) -> Value {
    let integer = integer_tag(b, tag);
    let (done, other) = (b.create_block(), b.create_block());
    let result = b.append_block_param(done, Type::I64);
    b.brif(integer, done, &[bits], other, &[]);
    b.switch_to_block(other);
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let double = b.icmp(IntCC::Eq, tag, num);
    b.guard(double, slow);
    let n = b.convert(ConvOp::Bitcast, Type::F64, bits);
    let converted = b.index_from_f64(n, Type::I64, slow);
    b.jump(done, &[converted]);
    b.switch_to_block(done);
    result
}

/// Equality stops at an empty tag before conversions, role dispatch
/// or representation-dependent comparisons. Keep a nonempty pair on
/// the original path, including any language-defined equality hooks.
pub(super) fn empty_equality(
    b: &mut FunctionBuilder<'_>, left: Value, right: Value, loose: bool, negate: bool, out: Block,
) {
    let last = b.iconst(Type::I32, i64::from(abi::HOLE));
    let a = b.icmp(IntCC::Ule, left, last);
    let c = b.icmp(IntCC::Ule, right, last);
    let empty = b.binary(Bin::Bor, a, c);
    let same = if loose { b.binary(Bin::Band, a, c) } else { b.icmp(IntCC::Eq, left, right) };
    let flag = if negate { emit::not(b, same) } else { same };
    let ordinary = b.create_block();
    b.brif(empty, out, &[flag], ordinary, &[]);
    b.switch_to_block(ordinary);
}

/// Compare two dynamic numeric words, preserving the operand order. The
/// runtime compares integer pairs without rounding, even outside the range
/// of exact doubles. A mixed pair needs at most one guarded conversion.
/// The caller excludes identity and leaves other tags to the service.
pub(super) fn compare_numbers(
    b: &mut FunctionBuilder<'_>, op: CmpOp, (ta, a): (Value, Value), (tb, c): (Value, Value), out: Block, slow: Block,
) {
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let left = b.icmp(IntCC::Eq, ta, num);
    let right = b.icmp(IntCC::Eq, tb, num);
    let both = b.binary(Bin::Band, left, right);
    let x = b.convert(ConvOp::Bitcast, Type::F64, a);
    let y = b.convert(ConvOp::Bitcast, Type::F64, c);
    let [floats, other, mixed, integers] = std::array::from_fn(|_| b.create_block());
    let lhs = b.append_block_param(floats, Type::F64);
    let rhs = b.append_block_param(floats, Type::F64);
    b.brif(both, floats, &[x, y], other, &[]);
    b.switch_to_block(other);
    let either = b.binary(Bin::Bor, left, right);
    b.brif(either, mixed, &[], integers, &[]);

    b.switch_to_block(integers);
    let (ia, ib) = (integer_tag(b, ta), integer_tag(b, tb));
    let valid = b.binary(Bin::Band, ia, ib);
    b.guard(valid, slow);
    // Word::int32 and Word::int both hold a signed I64.
    let result = emit::compare(b, op, a, c);
    b.jump(out, &[result]);

    b.switch_to_block(mixed);
    let tag = b.select(left, tb, ta);
    let bits = b.select(left, c, a);
    let number = super::typed::widen_number(b, tag, bits, true, slow);
    let x = b.select(left, x, number);
    let y = b.select(left, number, y);
    b.jump(floats, &[x, y]);

    b.switch_to_block(floats);
    let result = emit::compare(b, op, lhs, rhs);
    b.jump(out, &[result]);
}

/// Equality of two inline texts uses every payload bit, including length
/// and mode, but no name hint. An inline text cannot equal a longer one.
/// Equal buffer addresses prove equality. Distinct byte lengths prove a
/// mismatch even on views and ropes. Distinct flat prefixes do too, but a
/// matching prefix, boxed text, hooks and conversions need the service.
pub(super) fn text_equal(
    b: &mut FunctionBuilder<'_>, (ta, a): (Value, Value), (tb, c): (Value, Value), slow: Block,
) -> Value {
    let short = b.iconst(Type::I32, i64::from(abi::SHORT));
    let text = b.iconst(Type::I32, i64::from(abi::TEXT));
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let left = b.icmp(IntCC::Eq, ta, short);
    let right = b.icmp(IntCC::Eq, tb, short);
    let long_a = b.icmp(IntCC::Eq, ta, text);
    let long_b = b.icmp(IntCC::Eq, tb, text);
    let text_a = b.binary(Bin::Bor, left, long_a);
    let text_b = b.binary(Bin::Bor, right, long_b);
    let empty_a = b.icmp(IntCC::Ule, ta, hole);
    let empty_b = b.icmp(IntCC::Ule, tb, hole);
    let a_empty = b.binary(Bin::Band, empty_a, text_b);
    let b_empty = b.binary(Bin::Band, text_a, empty_b);
    let empty = b.binary(Bin::Bor, a_empty, b_empty);
    let both = b.binary(Bin::Band, text_a, text_b);
    let inline = b.binary(Bin::Bor, left, right);
    let same = b.icmp(IntCC::Eq, a, c);
    let decided = b.binary(Bin::Bor, inline, same);
    let strings = b.binary(Bin::Band, both, decided);
    let fits = b.binary(Bin::Bor, empty, strings);
    let (ready, buffers, prefix) = (b.create_block(), b.create_block(), b.create_block());
    b.brif(fits, ready, &[], buffers, &[]);
    b.switch_to_block(buffers);
    let counted = b.binary(Bin::Band, long_a, long_b);
    b.guard(counted, slow);
    use crate::string::{CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
    let x = load_length(b, MemKind::I32, a, LEN_OFFSET as i32);
    let y = load_length(b, MemKind::I32, c, LEN_OFFSET as i32);
    let equal_length = b.icmp(IntCC::Eq, x, y);
    b.brif(equal_length, prefix, &[], ready, &[]);
    b.switch_to_block(prefix);
    // Compare one complete word only if both headers own enough bytes.
    // The slow path decides equality of different buffers.
    let width = b.iconst(Type::I32, 8);
    let enough = b.icmp(IntCC::Uge, x, width);
    let left_cap = b.load(MemKind::I32, a, CAP_OFFSET as i32);
    let right_cap = b.load(MemKind::I32, c, CAP_OFFSET as i32);
    let either = b.binary(Bin::Bor, left_cap, right_cap);
    let indirect = b.iconst(Type::I32, i64::from(CONS | VIEW));
    let flags = b.binary(Bin::Band, either, indirect);
    let direct = b.unary(lumen_codegen::UnaryOp::Eqz, flags);
    let fits = b.binary(Bin::Band, direct, enough);
    b.guard(fits, slow);
    let x = b.load_bytes(a, DATA_OFFSET as i32);
    let y = b.load_bytes(c, DATA_OFFSET as i32);
    let different = b.icmp(IntCC::Ne, x, y);
    b.brif(different, ready, &[], slow, &[]);
    b.switch_to_block(ready);
    let same_tag = b.icmp(IntCC::Eq, ta, tb);
    b.binary(Bin::Band, same_tag, same)
}

/// [`text_equal`] where one of the two is a text for sure, of the tag `known`, and nothing is converted: whatever is no
/// text and nothing that only the service can open is something else. The answer goes to `out`.
pub(super) fn known_text_equal(b: &mut FunctionBuilder<'_>, (tag, bits): (Value, Value), (known, other): (u32, Value), out: Block, slow: Block) {
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let (known_tag, open) = (b.iconst(Type::I32, i64::from(known)), b.icmp(IntCC::Eq, tag, reference));
    let same_tag = b.icmp(IntCC::Eq, tag, known_tag);
    if known == abi::SHORT {
        let same_bits = b.icmp(IntCC::Eq, bits, other);
        let equal = b.binary(Bin::Band, same_tag, same_bits);
        b.brif(open, slow, &[], out, &[equal]);
        return;
    }
    let [texts, rest] = std::array::from_fn(|_| b.create_block());
    b.brif(same_tag, texts, &[], rest, &[]);
    b.switch_to_block(rest);
    let no = b.iconst(Type::I32, 0);
    b.brif(open, slow, &[], out, &[no]);
    b.switch_to_block(texts);
    let equal = text_equal(b, (known_tag, bits), (known_tag, other), slow);
    b.jump(out, &[equal]);
}

pub(super) fn short_truth(b: &mut FunctionBuilder<'_>, bits: Value) -> Value {
    let mask = b.iconst(Type::I64, 15 << 56);
    let len = b.binary(Bin::Band, bits, mask);
    emit::int_truth(b, len)
}

/// Ordinary short or counted primitive text, and the counted tag
/// separately for truthiness. A symbol can share a counted description.
pub(super) fn primitive_text(b: &mut FunctionBuilder<'_>, tag: Value, aux: Value) -> (Value, Value) {
    let short = b.iconst(Type::I32, i64::from(abi::SHORT));
    let text = b.iconst(Type::I32, i64::from(abi::TEXT));
    let symbol = b.iconst(Type::I32, i64::from(abi::TEXT_SYMBOL));
    let inline = b.icmp(IntCC::Eq, tag, short);
    let counted = b.icmp(IntCC::Eq, tag, text);
    let flag = b.binary(Bin::Band, aux, symbol);
    let ordinary = b.unary(lumen_codegen::UnaryOp::Eqz, flag);
    let heap_text = b.binary(Bin::Band, counted, ordinary);
    let fits = b.binary(Bin::Bor, inline, heap_text);
    (fits, counted)
}

/// All empty non-symbol strings use SHORT. A symbol can have a counted
/// buffer even if its description is empty, so leave it to the runtime.
pub(super) fn text_truth(
    b: &mut FunctionBuilder<'_>, tag: Value, aux: Value, bits: Value, rules: abi::Rules,
) -> (Value, Value) {
    let (fits, counted) = primitive_text(b, tag, aux);
    let truth = if rules.has(abi::Rules::FALSY_EMPTY_TEXT) {
        let nonempty = short_truth(b, bits);
        b.binary(Bin::Bor, counted, nonempty)
    } else { b.iconst(Type::I32, 1) };
    (fits, truth)
}

/// A shape test can decide truth only when the module cannot supply
/// a conversion, a boxed value or an empty-container override.
pub(in super::super) fn plain_table_truth(library: &crate::ir::Library, rules: abi::Rules) -> bool {
    !rules.has(abi::Rules::FALSY_EMPTY_TABLE)
        && !library.hooks.iter().any(|(role, _)| *role == abi::Hook::Truth)
        && !library.kinds.iter().any(|(kind, _)| *kind == abi::NAME_BOXED)
}

/// The caller proved tag <= INT32. A nil scratch word can have nonzero
/// payload, so the tag always wins over a test of the payload.
pub(super) fn scalar_truth(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value, rules: abi::Rules) -> Value {
    let boolean = b.iconst(Type::I32, i64::from(abi::BOOL));
    let present = b.icmp(IntCC::Uge, tag, boolean);
    let mut value = emit::int_truth(b, bits);
    if !rules.has(abi::Rules::FALSY_ZERO) {
        let numeric = b.icmp(IntCC::Ugt, tag, boolean);
        value = b.binary(Bin::Bor, numeric, value);
    }
    if rules.has(abi::Rules::FALSY_ZERO) {
        let num = b.iconst(Type::I32, i64::from(abi::NUM));
        let floating = b.icmp(IntCC::Eq, tag, num);
        // A tagged payload already lives in a word register. Strip the
        // sign and test the ordered range 1..=+infinity in one unsigned
        // comparison. Integer words, including i64::MIN, use their own test.
        let mask = b.iconst(Type::I64, i64::MAX);
        let magnitude = b.binary(Bin::Band, bits, mask);
        let as_number = if rules.has(abi::Rules::FALSY_NAN) {
            let one = b.iconst(Type::I64, 1);
            let infinity = b.iconst(Type::I64, f64::INFINITY.to_bits() as i64);
            let offset = b.binary(Bin::Isub, magnitude, one);
            b.icmp(IntCC::Ult, offset, infinity)
        } else { emit::int_truth(b, magnitude) };
        value = b.select(floating, as_number, value);
    }
    b.binary(Bin::Band, present, value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc};
    use Type::{I32, I64};

    #[test]
    fn short_texts_join_in_their_words() {
        use lumen_codegen::interp::{run, BufferEnv};
        for units in [aot_abi::BYTES, aot_abi::UTF16] {
            let mut f = Function::new("join", Signature::new(vec![Type::I64; 2], vec![Type::I64, Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let p = b.block_params(entry).to_vec();
            let (text, fits) = join_words(&mut b, p[0], p[1], units);
            b.ret(&[text, fits]);
            b.finish();
            let word = |mode: u32, s: &str| abi::Word::short(mode, s.as_bytes()).unwrap().bits;
            let join = |x: u64, y: u64| {
                let out = run(&f, &mut BufferEnv { mem: vec![] }, &[x, y]).unwrap();
                (out[1] != 0).then_some(out[0])
            };
            for (x, y) in [("", ""), ("a", ""), ("", "abcdefg"), ("abc", "defg"), ("abcdefg", ""), ("12", ":")] {
                assert_eq!(join(word(units, x), word(units, y)), Some(word(units, &format!("{x}{y}"))));
            }
            assert_eq!(join(word(units, "abcd"), word(units, "efgh")), None);
            let other = if units == aot_abi::BYTES { aot_abi::UTF16 } else { aot_abi::BYTES };
            assert_eq!(join(word(units, "a"), word(other, "b")), None);
            // Bytes are what they are. Of characters the halves could meet.
            assert_eq!(join(word(units, "\u{e9}"), word(units, "b")).is_some(), units == aot_abi::BYTES);
        }
    }

    #[test]
    fn empty_equality_honors_strictness_and_falls_back_on_nonempty_values() {
        for loose in [false, true] {
            for negate in [false, true] {
                let mut f = Function::new("empty_equality", Signature::new(vec![I32, I32], vec![I32]));
                let mut b = FunctionBuilder::new(&mut f);
                let entry = b.create_entry_block();
                let (x, y) = (b.block_params(entry)[0], b.block_params(entry)[1]);
                let out = b.create_block();
                let flag = b.append_block_param(out, I32);
                empty_equality(&mut b, x, y, loose, negate, out);
                let miss = b.iconst(I32, 2);
                b.ret(&[miss]);
                b.switch_to_block(out);
                b.ret(&[flag]);
                b.finish();
                lumen_codegen::verify::verify(&f).unwrap();
                let tags = [abi::NIL, abi::NULL, abi::HOLE, abi::BOOL, abi::NUM, abi::REF, abi::TEXT];
                for a in tags {
                    for c in tags {
                        let same = if loose { a <= abi::HOLE && c <= abi::HOLE } else { a == c };
                        let expected = if a > abi::HOLE && c > abi::HOLE { 2 } else { u64::from(same ^ negate) };
                        let actual = run(&f, &mut BufferEnv { mem: vec![] }, &[u64::from(a), u64::from(c)]).unwrap();
                        assert_eq!(actual, [expected]);
                    }
                }
            }
        }
    }

    #[test]
    fn a_last_append_argument_moves_its_owner_only_on_success() {
        let mut f = Function::new("give", Signature::new(vec![I64, I64], vec![I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry);
        let (src, dst) = (p[0], p[1]);
        let slow = b.create_block();
        super::super::borrowed::present(&mut b, src, slow);
        give_into(&mut b, src, dst);
        let ok = b.iconst(I32, 1);
        b.ret(&[ok]);
        b.switch_to_block(slow);
        let miss = b.iconst(I32, 0);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::REF, abi::TEXT, abi::SHORT, abi::NUM, abi::HOLE] {
            let mut env = BufferEnv { mem: vec![0; 256] };
            let head = u64::from(tag) | (19 << 32);
            env.store(32, 8, head);
            env.store(40, 8, 160);
            env.store(160, 4, 1);
            let before = env.mem.clone();
            assert_eq!(run(&f, &mut env, &[32, 64]).unwrap(), [u64::from(tag != abi::HOLE)]);
            if tag == abi::HOLE { assert_eq!(env.mem, before); continue; }
            assert_eq!(env.load(32, 8) | env.load(40, 8), 0);
            assert_eq!((env.load(64, 8), env.load(72, 8)), (head, 160));
            assert_eq!(env.load(160, 4), 1);
        }
    }

    /// Notes the word that it is to drop.
    struct Dropping { mem: BufferEnv, dropped: Vec<(u64, u64)> }

    impl Env for Dropping {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.mem.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.mem.store(addr, bytes, value) }
        fn call(&mut self, _: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!(args, [0, 176, 1]);
            // The new value is there by now.
            assert_eq!(self.load(168, 8), 288);
            let word = (self.load(192, 8), self.load(200, 8));
            self.dropped.push(word);
            self.store(192, 8, 0);
            self.store(200, 8, 0);
            Ok(vec![])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    #[test]
    fn stores_release_the_old_value_once_and_after_the_new_one_is_there() {
        for gives in [false, true] {
            let mut f = Function::new("store", Signature::new(vec![I64; 2], vec![]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (regs, dst) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let drop = b.func.import_function(replace_signature(), 9);
            let ctx = b.iconst(I64, 0);
            let tag = b.load(MemKind::I32, regs, 16);
            let (one, bytes) = (b.iconst(I32, 1), b.iconst(I64, 16));
            let from = b.binary(Bin::Iadd, regs, bytes);
            replace(&mut b, drop, (ctx, regs, one), (from, tag), dst, gives);
            b.ret(&[]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            for (old, owners, tag) in [
                (abi::REF, 2, abi::TEXT), (abi::REF, 2, abi::REF), (abi::NIL, 1, abi::REF), (abi::NUM, 0, abi::NUM), (abi::TEXT, 3, abi::NIL),
                (abi::REF, 1, abi::TEXT), (abi::TEXT, 1, abi::NUM), (abi::REF, 1, abi::REF), (abi::REF, u64::from(abi::STRONG_STICKY), abi::REF),
            ] {
                let mut env = Dropping { mem: BufferEnv { mem: vec![0; 512] }, dropped: vec![] };
                let head = u64::from(tag) | (19 << 32);
                for (at, value) in [(160, u64::from(old)), (168, 224), (192, head), (200, 288)] { env.store(at, 8, value); }
                env.store(224, 4, owners);
                env.store(288, 4, 1);
                run(&f, &mut env, &[176, 160]).unwrap();
                assert_eq!((env.load(160, 8), env.load(168, 8)), (head, 288));
                assert_eq!((env.load(192, 8), env.load(200, 8)), if gives { (0, 0) } else { (head, 288) });
                let last = abi::counted(old) && !(2..100).contains(&owners);
                assert_eq!(env.dropped, if last { vec![(u64::from(old), 224)] } else { vec![] });
                assert_eq!(env.load(224, 4), owners - u64::from(!last && abi::counted(old)));
                assert_eq!(env.load(288, 4), 1 + u64::from(!gives && abi::counted(tag)));
            }
        }
    }

    #[test]
    fn copying_into_a_vacant_slot_preserves_the_header_and_only_retains_the_source() {
        let mut f = Function::new("copy_empty", empty_signature());
        emit_copy_empty(&mut f);
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::NIL, abi::NUM, abi::TEXT, abi::REF] {
            for owners in [1, u64::from(abi::STRONG_STICKY)] {
                let mut env = BufferEnv { mem: vec![0; 128] };
                let head = u64::from(tag) | (17 << 32);
                env.store(32, 8, head);
                env.store(40, 8, 96);
                env.store(64, 8, u64::from(abi::NIL));
                env.store(72, 8, u64::MAX);
                env.store(96, 4, owners);
                run(&f, &mut env, &[32, 64]).unwrap();
                assert_eq!((env.load(64, 8), env.load(72, 8)), (head, 96));
                assert_eq!(env.load(96, 4), owners + u64::from(abi::counted(tag) && owners == 1));
            }
        }
    }

    #[test]
    fn vacant_ssa_slots_keep_plain_words_and_release_shared_handles_exactly_once() {
        let mut f = Function::new("vacate", vacate_signature());
        let mut b = FunctionBuilder::new(&mut f);
        emit_vacate(&mut b);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::REF, abi::TEXT, abi::SHORT, abi::NUM, abi::NIL] {
            for owners in [0, 1, 2, 4, u64::from(abi::STRONG_STICKY)] {
                let mut env = BufferEnv { mem: vec![0; 128] };
                let head = u64::from(tag) | (99 << 32);
                env.store(32, 8, head);
                env.store(40, 8, 96);
                env.store(96, 4, owners);
                let held = abi::counted(tag);
                let shared = held && (2..u64::from(abi::STRONG_STICKY)).contains(&owners);
                assert_eq!(run(&f, &mut env, &[32]).unwrap(), [u64::from(held && !shared)]);
                assert_eq!(env.load(32, 8), if shared { 0 } else { head });
                assert_eq!(env.load(40, 8), if shared { 0 } else { 96 });
                // Refusing a last or sticky owner must leave it untouched
                // for a retry. A shared handle was consumed exactly once.
                let after = env.mem.clone();
                assert_eq!(run(&f, &mut env, &[32]).unwrap(), [u64::from(held && !shared)]);
                assert_eq!(env.mem, after);
                assert_eq!(env.load(96, 4), owners - u64::from(shared));
            }
        }
    }

    #[test]
    fn text_truth_tests_the_inline_length_and_leaves_symbols_and_objects_alone() {
        for empty_false in [false, true] {
            let mut rules = abi::Rules::default();
            if empty_false { rules = rules.with(abi::Rules::FALSY_EMPTY_TEXT); }
            let mut f = Function::new("text_truth", Signature::new(vec![I32, I32, I64], vec![I32, I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let block = b.create_entry_block();
            let args = b.block_params(block).to_vec();
            let (ok, truth) = text_truth(&mut b, args[0], args[1], args[2], rules);
            b.ret(&[ok, truth]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let check = |tag: u32, aux: u32, bits| run(&f, &mut BufferEnv { mem: vec![] }, &[tag.into(), aux.into(), bits]).unwrap();
            assert_eq!(check(abi::SHORT, 2, 0x20 << 56), [1, u64::from(!empty_false)]);
            assert_eq!(check(abi::SHORT, 2, 0x21 << 56), [1, 1]);
            assert_eq!(check(abi::TEXT, 0x1230, 0x80), [1, 1]);
            assert_eq!(check(abi::TEXT, abi::TEXT_SYMBOL, 0x80)[0], 0);
            assert_eq!(check(abi::REF, 0, 0x80)[0], 0);
        }
    }

    #[test]
    fn plain_table_truth_requires_no_truth_hook_unboxing_or_length_test() {
        let rules = abi::Rules::default();
        let mut library = crate::ir::Library::default();
        assert!(plain_table_truth(&library, rules));
        assert!(!plain_table_truth(&library, rules.with(abi::Rules::FALSY_EMPTY_TABLE)));
        library.hooks.push((abi::Hook::Truth, "test".into()));
        assert!(!plain_table_truth(&library, rules));
        library.hooks.clear();
        library.kinds.push((abi::NAME_BOXED, "inner".into()));
        assert!(!plain_table_truth(&library, rules));
    }

    #[test]
    fn scalar_truth_keeps_empty_boolean_integer_zero_and_nan_rules_separate() {
        use abi::{Rules, Word};
        for falsy_zero in [false, true] {
            for falsy_nan in [false, true] {
                let mut rules = Rules::default();
                if falsy_zero { rules = rules.with(Rules::FALSY_ZERO); }
                if falsy_nan { rules = rules.with(Rules::FALSY_NAN); }
                let mut f = Function::new("truth", Signature::new(vec![I32, I64], vec![I32]));
                let mut b = FunctionBuilder::new(&mut f);
                let entry = b.create_entry_block();
                let (tag, bits) = (b.block_params(entry)[0], b.block_params(entry)[1]);
                let truth = scalar_truth(&mut b, tag, bits, rules);
                b.ret(&[truth]);
                b.finish();
                lumen_codegen::verify::verify(&f).unwrap();
                for (w, want) in [
                    (Word { tag: abi::NIL, aux: 99, bits: 77 }, false),
                    (Word { tag: abi::NULL, aux: 0, bits: 11 }, false),
                    (Word::bool(false), false), (Word::bool(true), true),
                    (Word::int32(0), !falsy_zero), (Word::int(-1), true),
                    (Word::num(-0.0), !falsy_zero), (Word::num(0.0), !falsy_zero),
                    (Word::int(i64::MIN), true), (Word::num(f64::from_bits(1)), true),
                    (Word::num(-f64::from_bits(1)), true), (Word::num(f64::NEG_INFINITY), true),
                    (Word::num(f64::from_bits(0xfff0_0000_0000_0001)), !falsy_zero || !falsy_nan),
                    (Word::num(f64::NAN), !falsy_zero || !falsy_nan), (Word::num(f64::INFINITY), true),
                ] {
                    let result = run(&f, &mut BufferEnv { mem: vec![] }, &[u64::from(w.tag), w.bits]).unwrap();
                    assert_eq!(result, [u64::from(want)], "{w:?}");
                }
            }
        }
    }

    #[test]
    fn indices_distinguish_integer_words_from_float_bits() {
        let mut f = Function::new("index", Signature::new(vec![I32, I64], vec![I64, I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (tag, bits) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let slow = b.create_block();
        let i = index(&mut b, tag, bits, slow);
        let ok = b.iconst(I32, 1);
        b.ret(&[i, ok]);
        b.switch_to_block(slow);
        let (zero, no) = (b.iconst(I64, 0), b.iconst(I32, 0));
        b.ret(&[zero, no]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let read = |t: u32, bits| run(&f, &mut BufferEnv { mem: vec![] }, &[u64::from(t), bits]).unwrap();
        for n in [i32::MIN, -9, 0, 3, i32::MAX] {
            let word = n as i64 as u64;
            for tag in [abi::INT, abi::INT32] { assert_eq!(read(tag, word), [word, 1]); }
            assert_eq!(read(abi::NUM, f64::from(n).to_bits()), [word, 1]);
        }
        assert_eq!(read(abi::NUM, (-0.0_f64).to_bits()), [0, 1]);
        for n in [f64::from_bits(1), 0.25, -5.75, f64::NAN, f64::INFINITY] {
            assert_eq!(read(abi::NUM, n.to_bits()), [0, 0]);
        }
        // Past every bound, whatever it converts to.
        let far = read(abi::NUM, (i64::MAX as f64).to_bits());
        assert!(far[1] == 0 || far[0] >= i64::MAX as u64, "{far:?}");
        for tag in [abi::BOOL, abi::FLOAT32, abi::SHORT, abi::REF] {
            assert_eq!(read(tag, 1), [0, 0]);
        }
    }

    #[test]
    fn mixed_comparison_handles_both_unknown_words_without_rounding_or_reordering() {
        use abi::Word;
        use crate::ir::Compare;
        use std::cmp::Ordering::{Equal, Greater, Less};

        for op in Compare::ALL {
            let Some(number) = op.number() else { assert_eq!(op, Compare::Same); continue };
            let mut f = Function::new("compare_numbers", Signature::new(vec![I32, I64, I32, I64], vec![I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let p = b.block_params(entry);
            let (left, right) = ((p[0], p[1]), (p[2], p[3]));
            let (out, slow) = (b.create_block(), b.create_block());
            let value = b.append_block_param(out, I32);
            compare_numbers(&mut b, number, left, right, out, slow);
            b.switch_to_block(out);
            b.ret(&[value]);
            b.switch_to_block(slow);
            let miss = b.iconst(I32, 2);
            b.ret(&[miss]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let check = |x: Word, y: Word, want: u64| {
                let args = [u64::from(x.tag), x.bits, u64::from(y.tag), y.bits];
                let result = run(&f, &mut BufferEnv { mem: vec![] }, &args).unwrap();
                assert_eq!(result, [want], "{x:?} {op:?} {y:?}");
            };
            let expected = |order| u64::from(match op {
                Compare::Eq | Compare::Strict => order == Some(Equal),
                Compare::Ne => order != Some(Equal),
                Compare::Lt => order == Some(Less),
                Compare::Le => matches!(order, Some(Less | Equal)),
                Compare::Gt => order == Some(Greater),
                Compare::Ge => matches!(order, Some(Greater | Equal)),
                Compare::Same => unreachable!(),
            });
            for (x, y, order) in [
                (Word::int(0), Word::num(-0.0), Some(Equal)),
                (Word::int32(-17), Word::num(-17.0), Some(Equal)),
                (Word::int32(i32::MIN), Word::int(-1), Some(Less)),
                (Word::int32(-1), Word::int32(1), Some(Less)),
                (Word::int32(5), Word::num(4.5), Some(Greater)),
                (Word::int(emit::EXACT), Word::num(emit::EXACT as f64), Some(Equal)),
                (Word::int(-emit::EXACT), Word::num(-emit::EXACT as f64), Some(Equal)),
                (Word::int(i64::MAX), Word::int(i64::MAX - 1), Some(Greater)),
                (Word::int(i64::MIN), Word::int32(i32::MIN), Some(Less)),
                (Word::num(f64::INFINITY), Word::int32(0), Some(Greater)),
                (Word::num(f64::NEG_INFINITY), Word::num(-0.0), Some(Less)),
                (Word::num(f64::NAN), Word::int(-1), None),
                (Word::num(f64::NAN), Word::num(f64::NAN), None),
            ] {
                check(x, y, expected(order));
                check(y, x, expected(order.map(std::cmp::Ordering::reverse)));
            }
            for n in [i64::MIN, -emit::EXACT - 1, emit::EXACT + 1, i64::MAX] {
                check(Word::int(n), Word::num(n as f64), 2);
                check(Word::num(n as f64), Word::int(n), 2);
            }
            // Booleans can coerce, identities can differ from equality and
            // objects can intercept the comparison. No inline interpretation.
            for tag in [abi::NIL, abi::NULL, abi::BOOL, abi::FLOAT32, abi::SHORT, abi::TEXT, abi::REF, abi::NATIVE] {
                let other = Word { tag, aux: 0, bits: 1 };
                for n in [Word::int(1), Word::int32(-1), Word::num(1.0)] {
                    check(n, other, 2);
                    check(other, n, 2);
                }
            }
        }
    }

    #[test]
    fn text_comparisons_require_equal_tags_and_complete_payloads() {
        let mut f = Function::new("text_equal", Signature::new(vec![I32, I64, I32, I64], vec![I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry);
        let (x, y) = ((p[0], p[1]), (p[2], p[3]));
        let slow = b.create_block();
        let equal = text_equal(&mut b, x, y, slow);
        b.ret(&[equal]);
        b.switch_to_block(slow);
        let miss = b.iconst(I32, 2);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        assert_eq!(super::super::super::regions::length_loads(&f), [(MemKind::I32, crate::string::LEN_OFFSET as i32); 2]);
        let word = 0x0100_0000_0000_0078u64;
        for (lhs, rhs, want) in [
            ((abi::SHORT, word), (abi::SHORT, word), 1),
            ((abi::SHORT, word), (abi::SHORT, word ^ (1 << 60)), 0),
            ((abi::SHORT, word), (abi::SHORT, word ^ (3 << 56)), 0),
            ((abi::SHORT, word), (abi::SHORT, word + 1), 0),
            ((abi::SHORT, word), (abi::TEXT, word), 0),
            ((abi::TEXT, 80), (abi::TEXT, 80), 1),
            ((abi::TEXT, 80), (abi::TEXT, 96), 2),
            ((abi::NIL, 0), (abi::SHORT, 0), 0),
            ((abi::NULL, 0), (abi::TEXT, 80), 0),
            ((abi::REF, 80), (abi::TEXT, 80), 2),
            ((abi::NUM, 0), (abi::SHORT, 0), 2),
            ((abi::NIL, 0), (abi::NULL, 0), 2),
        ] {
            for ((ta, a), (tb, c)) in [(lhs, rhs), (rhs, lhs)] {
                let args = [u64::from(ta), a, u64::from(tb), c];
                assert_eq!(run(&f, &mut BufferEnv { mem: vec![0; 128] }, &args).unwrap(), [want]);
            }
        }
        // Where one side is known, nothing but what the service can open is left to it.
        for (known, other) in [(abi::SHORT, word), (abi::TEXT, 80)] {
            let mut f = Function::new("known_text_equal", Signature::new(vec![I32, I64], vec![I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let &[tag, bits] = b.block_params(entry) else { unreachable!() };
            let [out, slow] = std::array::from_fn(|_| b.create_block());
            let answer = b.append_block_param(out, I32);
            let fixed = b.iconst(I64, other as i64);
            known_text_equal(&mut b, (tag, bits), (known, fixed), out, slow);
            b.switch_to_block(out);
            b.ret(&[answer]);
            b.switch_to_block(slow);
            let miss = b.iconst(I32, 2);
            b.ret(&[miss]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            for tag in [abi::NIL, abi::NULL, abi::HOLE, abi::BOOL, abi::INT, abi::NUM, abi::SHORT, abi::TEXT, abi::REF] {
                let bits = if tag == abi::TEXT { 80 } else { word };
                let want = if tag == abi::REF { 2 } else { u64::from(tag == known) };
                assert_eq!(run(&f, &mut BufferEnv { mem: vec![0; 128] }, &[u64::from(tag), bits]).unwrap(), [want], "{tag} with {known}");
            }
        }
        use crate::string::{CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
        let check = |length: u32, kind: u32, first: u64| {
            let mut env = BufferEnv { mem: vec![0; 128] };
            let args = [u64::from(abi::TEXT), 16, u64::from(abi::TEXT), 64];
            for (at, n, flags, bits) in [(16, 8, 0, 7), (64, length, kind, first)] {
                env.mem[at + LEN_OFFSET..][..4].copy_from_slice(&n.to_le_bytes());
                env.mem[at + CAP_OFFSET..][..4].copy_from_slice(&flags.to_le_bytes());
                env.mem[at + DATA_OFFSET..][..8].copy_from_slice(&bits.to_le_bytes());
            }
            run(&f, &mut env, &args).unwrap()[0]
        };
        assert_eq!(check(8, 0, 7), 2);
        assert_eq!(check(8, 0, 8), 0);
        for kind in [VIEW, CONS] {
            assert_eq!(check(8, kind, 8), 2);
            assert_eq!(check(9, kind, 8), 0);
        }
    }

    struct Clearing {
        data: BufferEnv,
        cleared: bool,
    }

    impl Env for Clearing {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.data.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.data.store(addr, bytes, value); }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!(f.id, 7);
            assert_eq!(args, [13, 16, 1, 0, 0, 0]);
            assert!(!self.cleared);
            self.cleared = true;
            // Clearing the last owner destroys the source slot and drops
            // its reference. The result must own that reference already.
            assert_eq!(self.load(144, 4), 2);
            self.store(144, 4, 1);
            self.data.mem[80..96].fill(0xff);
            Ok(vec![0])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> {
            unreachable!()
        }
    }

    fn cleanup_function(replace: bool) -> Function {
        let sig = if replace { replace_signature() } else { clear_signature() };
        let mut f = Function::new("cleanup", sig);
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        let clear = f.import_function(sig, 7);
        let mut b = FunctionBuilder::new(&mut f);
        if replace { emit_replace(&mut b, clear); } else { emit_clear(&mut b, clear); }
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    #[test]
    fn return_plan_budgets_code_and_separates_holes_and_scalar_runs() {
        use Span::*;
        let dirty = (1..=153).map(|r| (r, true)).collect::<Vec<_>>();
        assert_eq!(plan(&dirty), [Scan(1, 154)]);
        assert!(cost(&plan(&dirty)) < cost(&[Release(1), Release(2)]));
        let dirty = (1..=41).filter(|&r| r != 39)
            .map(|r| (r, matches!(r, 1 | 6 | 7 | 11 | 38 | 40 | 41))).collect::<Vec<_>>();
        assert_eq!(plan(&dirty), [
            Release(1), Zero(2, 6), Scan(6, 12), Zero(12, 38), Release(38), Release(40), Release(41),
        ]);
        assert!(plan(&[]).is_empty());
    }

    #[test]
    fn return_plan_covers_each_dirty_word_once_for_every_short_mask() {
        for mask in 0..1024 {
            let dirty = (1..=10).map(|r| (r, mask & (1 << (r - 1)) != 0)).collect::<Vec<_>>();
            let mut next = 1;
            for span in plan(&dirty) {
                let (first, end) = match span {
                    Span::Release(r) => (r, r + 1),
                    Span::Zero(a, b) | Span::Scan(a, b) => (a, b),
                };
                assert_eq!(next, first);
                assert!(first < end && end <= 11);
                if matches!(span, Span::Zero(..)) {
                    assert!((first..end).all(|r| !dirty[r as usize - 1].1));
                }
                next = end;
            }
            assert_eq!(next, 11);
        }
    }

    #[test]
    fn word_cleanup_covers_exact_frames_with_dirty_nil_metadata_and_short_tails() {
        let f = cleanup_function(false);
        for first in 0..=2u64 {
            for len in 0..=17u64 {
                // Place the end exactly at the buffer limit. Even a speculative
                // grouped load across this bound would panic in BufferEnv.
                let end = first + len;
                let start = 16 + first as usize * 16;
                let mut env = BufferEnv { mem: vec![0xad; 16 + end as usize * 16] };
                for i in first..end {
                    let tag = [abi::NIL, abi::NUM, abi::INT32, abi::BOOL][i as usize % 4];
                    env.store(16 + i * 16, 4, u64::from(tag));
                }
                run(&f, &mut env, &[13, 16, first, end]).unwrap();
                assert!(env.mem[..start].iter().all(|&b| b == 0xad));
                assert!(env.mem[start..].iter().all(|&b| b == 0));
            }
        }
    }

    struct Releases {
        data: BufferEnv,
        order: Vec<u64>,
    }

    impl Env for Releases {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.data.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.data.store(addr, bytes, value); }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            if f.id == 8 {
                run(&cleanup_function(false), self, args).unwrap();
                return Ok(vec![]);
            }
            let index = args[2];
            assert_eq!(f.id, 7);
            assert_eq!(args, [13, 16, index, 0, 0, 0]);
            let at = 16 + index * 16;
            assert!(self.data.mem[32..at as usize].iter().all(|&b| b == 0));
            let handle = self.load(at + 8, 8);
            let owners = self.load(handle, 4);
            assert!(owners == 1 || owners == u64::from(abi::STRONG_STICKY));
            if owners == 1 { self.store(handle, 4, 0); }
            self.store(at, 8, 0);
            self.store(at + 8, 8, 0);
            self.order.push(index);
            Ok(vec![0])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> {
            unreachable!()
        }
    }

    #[test]
    fn word_cleanup_keeps_release_order_across_plain_groups_and_shared_aliases() {
        let f = cleanup_function(false);
        let mut env = Releases { data: BufferEnv { mem: vec![0; 512] }, order: vec![] };
        for i in 1..=13 { env.store(24 + i * 16, 8, 0xdeadbeef); }
        for (i, tag, handle) in [
            (1, abi::REF, 320), (4, abi::TEXT, 352), (9, abi::REF, 320),
            (10, abi::REF, 384), (12, abi::TEXT, 416), (13, abi::TEXT, 448),
        ] {
            env.store(16 + i * 16, 4, u64::from(tag));
            env.store(24 + i * 16, 8, handle);
        }
        let sticky = u64::from(abi::STRONG_STICKY);
        for (handle, count) in [(320, 2), (352, sticky), (384, 1), (416, 3), (448, 1)] {
            env.store(handle, 4, count);
        }
        env.data.mem[240..256].fill(0xa6);
        run(&f, &mut env, &[13, 16, 1, 14]).unwrap();
        assert_eq!(env.order, [4, 9, 10, 13]);
        assert_eq!(env.load(320, 4), 0);
        assert_eq!(env.load(352, 4), sticky);
        assert_eq!(env.load(416, 4), 2);
        assert_eq!(&env.data.mem[32..240], &[0; 208]);
        assert_eq!(&env.data.mem[240..256], &[0xa6; 16]);
    }

    #[test]
    fn dense_and_isolated_owners_share_an_ordered_exit() {
        let mut f = Function::new("mixed", Signature::new(vec![I64, I64], vec![]));
        let clear = f.import_function(Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]), 7);
        let scan = f.import_function(clear_signature(), 8);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let [ctx, regs] = b.block_params(entry) else { unreachable!() };
        let (ctx, regs) = (*ctx, *regs);
        let dirty = (1..=25).map(|r| (r, matches!(r, 1 | 20 | 21 | 23 | 24 | 25))).collect::<Vec<_>>();
        let spans = plan(&dirty);
        assert_eq!(spans, [Span::Release(1), Span::Zero(2, 20), Span::Scan(20, 26)]);
        emit_exit(&mut b, clear, Some(scan), ctx, regs, &spans);
        b.ret(&[]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Releases { data: BufferEnv { mem: vec![0; 640] }, order: vec![] };
        for r in 1..=25 {
            env.store(16 + r * 16, 4, u64::from(abi::NUM));
            env.store(24 + r * 16, 8, 42);
        }
        for (r, handle) in [(1, 512), (20, 544), (23, 512), (25, 576)] {
            env.store(16 + r * 16, 4, u64::from(abi::REF));
            env.store(24 + r * 16, 8, handle);
            env.store(handle, 4, if handle == 512 { 2 } else { 1 });
        }
        run(&f, &mut env, &[13, 16]).unwrap();
        assert_eq!(env.order, [20, 23, 25]);
        assert!(env.data.mem[32..432].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_scan_can_reenter_and_unwind_from_a_last_owner() {
        struct Callbacks<'a> {
            frame: &'a Function,
            data: BufferEnv,
            order: Vec<(u64, u64)>,
            interrupt: bool,
        }
        impl Env for Callbacks<'_> {
            fn load(&mut self, a: u64, n: u32) -> u64 { self.data.load(a, n) }
            fn store(&mut self, a: u64, n: u32, v: u64) { self.data.store(a, n, v); }
            fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
                if f.id == 8 { return run(&cleanup_function(false), self, args); }
                assert_eq!(f.id, 7);
                let (base, index) = (args[1], args[2]);
                let at = base + index * 16;
                let handle = self.load(at + 8, 8);
                assert_eq!(self.load(handle, 4), 1);
                self.store(handle, 4, 0);
                self.store(at, 8, 0);
                self.store(at + 8, 8, 0);
                self.order.push((base, index));
                if (base, index) == (16, 1) {
                    let frame = self.frame;
                    run(frame, self, &[13, 144])?;
                }
                // A service status is always OK for Clear. An unwind
                // leaves the call itself, represented by Env's Err.
                if (base, index) == (144, 2) && self.interrupt { return Err(42); }
                Ok(vec![0])
            }
            fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        }
        let mut f = Function::new("reenter", Signature::new(vec![I64, I64], vec![]));
        let clear = f.import_function(Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]), 7);
        let scan = f.import_function(clear_signature(), 8);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let [ctx, regs] = b.block_params(entry) else { unreachable!() };
        let (ctx, regs) = (*ctx, *regs);
        emit_exit(&mut b, clear, Some(scan), ctx, regs, &[Span::Scan(1, 7)]);
        b.ret(&[]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for interrupt in [false, true] {
            let mut env = Callbacks { frame: &f, data: BufferEnv { mem: vec![0; 384] }, order: vec![], interrupt };
            for (base, index, handle) in [(16, 1, 288), (16, 4, 304), (144, 2, 320), (144, 6, 336)] {
                env.store(base + index * 16, 4, u64::from(abi::REF));
                env.store(base + index * 16 + 8, 8, handle);
                env.store(handle, 4, 1);
            }
            let result = run(&f, &mut env, &[13, 16]);
            if interrupt {
                assert_eq!(result, Err(42));
                assert_eq!(env.order, [(16, 1), (144, 2)]);
                assert_eq!((env.load(304, 4), env.load(336, 4)), (1, 1));
                // The unwinder can visit both frames from the beginning.
                for base in [144, 16] { run(&f, &mut env, &[13, base]).unwrap(); }
            } else {
                result.unwrap();
            }
            assert_eq!(env.order, [(16, 1), (144, 2), (144, 6), (16, 4)]);
            assert!(env.data.mem.iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn return_releases_each_owner_once_and_skips_clean_slots() {
        let mut f = Function::new("return", Signature::new(vec![I64, I64], vec![]));
        let clear = f.import_function(Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]), 7);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let [ctx, regs] = b.block_params(entry) else { unreachable!() };
        let (ctx, regs) = (*ctx, *regs);
        let spans = plan(&[(1, true), (3, false), (4, true), (6, true)]);
        emit_exit(&mut b, clear, None, ctx, regs, &spans);
        b.ret(&[]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for alias in [false, true] {
            let mut env = Releases { data: BufferEnv { mem: vec![0; 320] }, order: vec![] };
            env.store(16, 8, 77);
            env.store(64, 8, u64::from(abi::NUM));
            env.store(72, 8, 42);
            for r in [1, 4, 6] {
                env.store(16 + r * 16, 4, u64::from(if r == 4 && !alias { abi::BOOL } else { abi::REF }));
                env.store(24 + r * 16, 8, if r == 6 { 256 } else { 224 });
            }
            env.store(224, 4, if alias { 2 } else { 1 });
            env.store(256, 4, 1);
            env.data.mem[128..224].fill(0xa6);
            run(&f, &mut env, &[13, 16]).unwrap();
            assert_eq!(env.order, [if alias { 4 } else { 1 }, 6]);
            assert_eq!(env.load(224, 4), 0);
            assert_eq!(env.load(256, 4), 0);
            assert_eq!(env.load(16, 8), 77);
            assert!(env.data.mem[32..128].iter().all(|&b| b == 0));
            assert!(env.data.mem[128..224].iter().all(|&b| b == 0xa6));
        }
    }

    #[test]
    fn word_cleanup_immediate_replacement_skips_intermediate_nil_for_shared_slots() {
        let f = cleanup_function(true);
        let sticky = u64::from(abi::STRONG_STICKY);
        for count in [1, 2, 17, sticky] {
            let mut env = Releases { data: BufferEnv { mem: vec![0; 128] }, order: vec![] };
            env.store(32, 8, u64::from(abi::TEXT) | (21 << 32));
            env.store(40, 8, 96);
            env.store(96, 4, count);
            let word = env.data.mem[32..48].to_vec();
            run(&f, &mut env, &[13, 16, 1]).unwrap();
            if count == 1 || count == sticky {
                assert_eq!(env.order, [1]);
                assert_eq!(&env.data.mem[32..48], &[0; 16]);
            } else {
                assert!(env.order.is_empty());
                assert_eq!(&env.data.mem[32..48], word.as_slice());
            }
            assert_eq!(env.load(96, 4), if count == sticky { sticky } else { count - 1 });
        }
    }

    #[test]
    fn adjacent_word_cleanup_honors_both_bounds_and_releases_aliases_once_each() {
        let f = cleanup_function(false);
        let mut env = Clearing { data: BufferEnv { mem: vec![0; 192] }, cleared: false };
        env.store(16, 8, u64::from(abi::NUM));
        env.store(24, 8, 41.0f64.to_bits());
        env.store(32, 4, u64::from(abi::REF));
        env.store(40, 8, 128);
        env.store(128, 4, 1);
        env.store(144, 4, 2);
        env.store(160, 4, 3);
        for at in [48, 64] {
            env.store(at, 4, u64::from(abi::REF));
            env.store(at + 8, 8, 160);
        }
        let original = env.data.mem.clone();
        run(&f, &mut env, &[13, 16, 1, 1]).unwrap();
        assert_eq!(env.data.mem, original);
        run(&f, &mut env, &[13, 16, 1, 4]).unwrap();
        assert!(env.cleared);
        assert_eq!(&env.data.mem[16..32], &original[16..32]);
        assert_eq!(&env.data.mem[32..80], &[0; 48]);
        assert_eq!(env.load(160, 4), 1);
        // A second pass over nil words cannot release either object.
        run(&f, &mut env, &[13, 16, 1, 4]).unwrap();
        assert_eq!(env.load(160, 4), 1);
        assert_eq!(&env.data.mem[80..96], &[0xff; 16]);
    }

    #[test]
    fn vacant_slot_copy_preserves_hints_and_only_touches_counted_payloads() {
        let mut f = Function::new("take", Signature::new(vec![I64], vec![I64, I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let src = b.block_params(entry)[0];
        let tag = b.load(MemKind::I32, src, abi::TAG_OFFSET as i32);
        let (head, bits) = retained(&mut b, src, tag);
        b.ret(&[head, bits]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::NIL, abi::SHORT, abi::NUM, abi::REF, abi::TEXT] {
            for owners in [1, 23, u64::from(abi::STRONG_STICKY)] {
                let mut env = BufferEnv { mem: vec![0; 128] };
                let aux = 0x8100_0004;
                // A spurious read through a scalar cannot pass in BufferEnv.
                let bits = if tag < abi::REF { u64::MAX - 8 } else { 96 };
                env.store(32, 4, u64::from(tag));
                env.store(36, 4, aux);
                env.store(40, 8, bits);
                env.store(96, 4, owners);
                let before = env.load(32, 8);
                assert_eq!(run(&f, &mut env, &[32]).unwrap(), [before, bits]);
                assert_eq!(env.load(36, 4), aux);
                let more = u64::from(tag >= abi::REF && owners != u64::from(abi::STRONG_STICKY));
                assert_eq!(env.load(96, 4), owners + more);
            }
        }
    }

    #[test]
    fn slot_copy_keeps_ownership_when_destination_holds_the_source() {
        let mut f = Function::new("copy", signature());
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        let clear = f.import_function(sig, 7);
        let mut b = FunctionBuilder::new(&mut f);
        emit_copy(&mut b, clear);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::TEXT, abi::REF] {
            for owners in [1, 2, 81] {
                let mut env = Clearing { data: BufferEnv { mem: vec![0; 176] }, cleared: false };
                env.store(32, 4, u64::from(abi::REF));
                env.store(40, 8, 128);
                env.store(128, 4, owners);
                env.store(80, 4, u64::from(tag));
                env.store(84, 4, 0x3450);
                env.store(88, 8, 144);
                env.store(144, 4, 1);
                run(&f, &mut env, &[13, 16, 80, 1]).unwrap();
                assert_eq!(env.cleared, owners == 1);
                assert_eq!(env.load(32, 4), u64::from(tag));
                assert_eq!(env.load(36, 4), 0x3450);
                assert_eq!(env.load(40, 8), 144);
                assert_eq!(env.load(144, 4), if owners == 1 { 1 } else { 2 });
                if owners > 1 { assert_eq!(env.load(128, 4), owners - 1); }
            }
        }
        for owners in [1, 4, u64::from(abi::STRONG_STICKY)] {
            let mut env = BufferEnv { mem: vec![0; 176] };
            env.store(32, 4, u64::from(abi::REF));
            env.store(40, 8, 128);
            env.store(128, 4, owners);
            // Copy to another plain destination. A saturated count stays saturated.
            run(&f, &mut env, &[13, 16, 32, 2]).unwrap();
            assert_eq!(env.load(128, 4), (owners + 1).min(u64::from(abi::STRONG_STICKY)));
            assert_eq!(env.load(56, 8), 128);
        }
    }
}
