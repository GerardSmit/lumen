//! Calls from a typed body. A number that is an argument goes to the callee out of its machine register, and a loan
//! with an owner of its own, which the callee takes. Neither passes through the activation here. A result that is
//! expected to be a number comes back in a register.
//!
//! [`Lower::passable`] identifies calls to [`Lower::plain_call`]. A guarded push can also take a number directly.
use super::*;
use super::super::{direct, records::Literal, Results};
use crate::ir::Op;

/// The arguments of the current call that are not in their registers.
#[derive(Default)]
pub(in super::super) struct Passing {
    pub numbers: Vec<(u32, Value)>,
    pub loans: Vec<(u32, (Value, Value))>,
    /// The names of a literal, without owners of their own, see [`Self::literal`].
    pub names: Vec<(u32, (Value, Value))>,
    /// The current instruction is this literal. All its numbers are among the loans.
    pub literal: Option<Literal>,
}

/// The position that an attempt reads a unit of a text at, or the key that it looks for, when that is a number in a
/// machine register.
fn position(f: &ir::Function, pc: usize) -> Option<u32> {
    use Intrinsic as I;
    let Op::Attempt { id: I::TextUnitAt | I::TextCodePointAt | I::TextCharAt | I::MapHas | I::MapDelete | I::MapGet | I::MapSet | I::SetAdd, args, on, callee, dst, .. } = &f.code[pc].op
        else { return None };
    let (&at, rest) = args.split_first()?;
    (at != *on && *callee != Some(at) && at != *dst && !rest.contains(&at)).then_some(at as u32)
}

/// Keep a temporary out of the activation when only a missed push can read it again.
/// The receiver and method guards still read their normal operands from the frame.
fn pushed(f: &ir::Function, pc: usize, ends: &ir::live::Ends) -> Option<u32> {
    let Op::Attempt { id: Intrinsic::ListPush, args, on, callee, dst, .. } = &f.code[pc].op else { return None };
    let &[src] = args.as_slice() else { return None };
    if src == *on || *callee == Some(src) || src == *dst || !ends.free_at(pc + 1, src) { return None; }
    let r = src as u32;
    super::super::unnamed_range(f, r, r + 1).then_some(r)
}

impl Passing {
    pub fn is_empty(&self) -> bool { self.numbers.is_empty() && self.loans.is_empty() && self.names.is_empty() && self.literal.is_none() }

    /// The two halves of what is passed for the register `r` of a literal.
    pub fn word(&self, r: u32) -> Option<(Value, Value)> { self.loans.iter().chain(&self.names).find(|(at, _)| *at == r).map(|(_, word)| *word) }

    /// The shape of a call of the closure in `a`, and its values in the order of the arguments.
    pub fn shape(&self, a: u32, number: bool) -> (direct::Shape, Vec<Value>) {
        let mut shape = direct::Shape { number, ..Default::default() };
        let mut values: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
        for &(r, v) in &self.numbers {
            shape.numbers |= 1 << (r - a - 1);
            values.insert(r, vec![v]);
        }
        for &(r, (head, bits)) in &self.loans {
            shape.words |= 1 << (r - a - 1);
            values.insert(r, vec![head, bits]);
        }
        (shape, values.into_values().flatten().collect())
    }
}

impl Lower<'_, '_, '_> {
    /// The registers of the arguments of the call at the current instruction and whether the callee takes them out of
    /// there, when the call can take values instead.
    fn passable(&mut self) -> Option<(std::ops::Range<u32>, bool)> {
        let f = self.f;
        let Op::Call { callee, receiver, args, results: Results::To { first, count } } = &f.code[self.pc].op else { return None };
        let a = *callee as u32;
        let in_a_row = args.regs.iter().enumerate().all(|(i, &r)| r == callee + 1 + i);
        if args.open || !in_a_row || args.regs.len() as u32 > direct::ARGS || *count > 1 || *count == 1 && first != callee { return None; }
        // Each of these has a way of its own, which reads the registers.
        if self.cold() || self.build.ir.suspends || self.streams.contains_key(&self.pc) || self.sites.contains_key(&(self.unit, self.pc))
            || receiver.is_some() && self.calls_builtin(a) || self.build.call_site(self.unit, self.pc) == 0 { return None; }
        let hands = self.args_end(*callee, args) && (*count == 1 || self.ends.ends(self.pc, *callee));
        Some((a + 1..a + 1 + args.regs.len() as u32, hands))
    }

    /// Take the loans that the call at the current instruction hands over, each with an owner now. A handler that reads
    /// one finds it in its register instead. Gives their registers.
    pub(super) fn pass_loans(&mut self, read: impl Fn(u32) -> bool) -> Result<BTreeSet<u32>, String> {
        let mut passed = BTreeSet::new();
        let Some((args, true)) = self.passable() else { return Ok(passed) };
        for r in args {
            if read(r) { continue; }
            let Some((head, bits)) = self.loan(r) else { continue };
            let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
            direct::retain(&mut self.b, tag, bits);
            self.passing.loans.push((r, (head, bits)));
            passed.insert(r);
        }
        Ok(passed)
    }

    /// Take the numbers that the call at the current instruction hands over. Gives their registers.
    pub(super) fn pass_numbers(&mut self, before: &Regs) -> Result<BTreeSet<u32>, String> {
        let mut passed = BTreeSet::new();
        let args = if let Some(r) = pushed(self.f, self.pc, &self.ends).or_else(|| position(self.f, self.pc)) { r..r + 1 }
            else if let Some((args, _)) = self.passable() { args }
            else { return Ok(passed) };
        let bail = self.b.current_block().ok_or("no current block")?;
        for r in args.filter(|r| before.get(r) == Some(&Kind::Num)) {
            let v = self.numbers(bail)?.get(r, Type::F64);
            self.passing.numbers.push((r, v));
            passed.insert(r);
        }
        Ok(passed)
    }

    /// Take the loans that `literal` is made of. Gives their registers.
    pub(super) fn pass_words(&mut self, literal: &Literal) -> BTreeSet<u32> {
        let mut passed = BTreeSet::new();
        for (i, &r) in literal.items.iter().enumerate() {
            let Some((head, bits)) = self.loan(r) else { continue };
            if literal.named && i % 2 == 0 {
                self.passing.names.push((r, (head, bits)));
            } else {
                let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
                direct::retain(&mut self.b, tag, bits);
                self.passing.loans.push((r, (head, bits)));
            }
            passed.insert(r);
        }
        passed
    }

    /// Take the numbers that `literal` is made of, which is what the current instruction makes. Gives their registers.
    pub(super) fn pass_literal(&mut self, literal: &Literal, before: &Regs) -> Result<BTreeSet<u32>, String> {
        let mut passed = BTreeSet::new();
        let bail = self.b.current_block().ok_or("no current block")?;
        for &r in &literal.items {
            let Some((kind, ty)) = before.get(&r).and_then(|k| Some((*k, k.ty()?))) else { continue };
            let tag = kind.tag().ok_or("a value without a tag")?;
            let v = self.numbers(bail)?.get(r, ty);
            let (_, bits) = Self::promoted_bits(&mut self.b, kind, v);
            let bits = if kind == Kind::Num { self.b.convert(ConvOp::Bitcast, Type::I64, bits) } else { bits };
            let head = self.b.iconst(Type::I64, i64::from(tag));
            self.passing.loans.push((r, (head, bits)));
            passed.insert(r);
        }
        self.passing.literal = Some(literal.clone());
        Ok(passed)
    }

    /// The number in `r` among those that `passing` has, as an integer. Control goes to `slow` when it is none.
    pub(in super::super) fn promoted_index(&mut self, r: u32, passing: &Passing, slow: Block) -> Result<Option<Value>, String> {
        let Some(&(_, v)) = passing.numbers.iter().find(|(at, _)| *at == r) else { return Ok(None) };
        if self.overlay()?.whole.contains(&r) { return Ok(Some(self.numbers(slow)?.get(r, Type::I64))); }
        Ok(Some(super::packed::index_word(&mut self.b, (v, Kind::Num), slow)))
    }

    /// Whether the integer in the register `r` is known to be one as a key, too, see [`abi::EXACT`].
    pub(in super::super) fn small(&self, r: u32) -> bool {
        let limit = super::super::super::whole::EXACT;
        self.overlay.as_ref().and_then(|o| o.whole.get(r)).is_some_and(|range| range.lo > -limit && range.hi < limit)
    }

    /// Put the values in the registers after all.
    pub(in super::super) fn settle(&mut self, passing: Passing) -> Result<(), String> {
        for (r, v) in passing.numbers { self.write_back(&[(r, Kind::Num, v)])?; }
        for &(_, (head, bits)) in &passing.names {
            let tag = self.b.convert(ConvOp::Wrap, Type::I32, head);
            direct::retain(&mut self.b, tag, bits);
        }
        for (r, (head, bits)) in passing.loans.into_iter().chain(passing.names) {
            self.put_word(r, head, bits);
            self.known.remove(&r);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{Function, Signature};

    #[test]
    fn only_a_push_temporary_dead_on_success_can_wait_for_the_miss() {
        let pick = |live: bool, receiver: bool, method: bool| {
            let mut b = ir::Builder::new("push", 1);
            let (src, dst) = (b.reg(), b.reg());
            b.constant(src, Const::Num(-0.0));
            let other = b.label();
            let kinds = ir::Kinds::of(&[abi::ON_LIST]);
            b.emit(Op::Attempt {
                dst, id: Intrinsic::ListPush, on: if receiver { src } else { 0 }, kinds,
                callee: method.then_some(src), args: vec![src], other,
            });
            b.ret([if live { src } else { dst }]);
            b.bind(other);
            b.ret([src]);
            let f = b.finish().unwrap();
            let ends = ir::live::Ends::of(&f);
            assert!(!ends.ends(1, src));
            pushed(&f, 1, &ends)
        };
        assert!(pick(false, false, false).is_some());
        assert_eq!(pick(true, false, false), None);
        assert_eq!(pick(false, true, false), None);
        assert_eq!(pick(false, false, true), None);
    }

    #[test]
    fn values_go_in_the_order_of_the_arguments() {
        let mut f = Function::new("f", Signature::new(vec![], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let v: Vec<Value> = (0..4).map(|n| b.iconst(Type::I64, n)).collect();
        // Loans are taken first.
        let passing = Passing { numbers: vec![(8, v[0]), (11, v[1])], loans: vec![(10, (v[2], v[3]))], ..Default::default() };
        let (shape, values) = passing.shape(7, true);
        assert_eq!(shape, direct::Shape { numbers: 0b1001, words: 0b100, number: true });
        assert_eq!(values, [v[0], v[2], v[3], v[1]]);
        assert_eq!(Passing::default().shape(7, false).0, direct::Shape::default());
        b.ret(&[]);
        b.finish();
    }
}
