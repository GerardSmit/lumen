//! Calls from a typed body. A number that is an argument goes to the callee out of its machine register, and a loan
//! with an owner of its own, which the callee takes. Neither passes through the activation here. A result that is
//! expected to be a number comes back in a register.
//!
//! [`Lower::passable`] says beforehand which calls end in [`Lower::plain_call`], the only one that takes values.
use super::*;
use super::super::{direct, Results};
use crate::ir::Op;

/// The arguments of the current call that are not in their registers.
#[derive(Default)]
pub(in super::super) struct Passing {
    pub numbers: Vec<(u32, Value)>,
    pub loans: Vec<(u32, (Value, Value))>,
}

impl Passing {
    pub fn is_empty(&self) -> bool { self.numbers.is_empty() && self.loans.is_empty() }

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
        let Some((args, _)) = self.passable() else { return Ok(passed) };
        let bail = self.b.current_block().ok_or("no current block")?;
        for r in args.filter(|r| before.get(r) == Some(&Kind::Num)) {
            let v = self.numbers(bail)?.get(r, Type::F64);
            self.passing.numbers.push((r, v));
            passed.insert(r);
        }
        Ok(passed)
    }

    /// Put the values in the registers after all.
    pub(in super::super) fn settle(&mut self, passing: Passing) -> Result<(), String> {
        for (r, v) in passing.numbers { self.write_back(&[(r, Kind::Num, v)])?; }
        for (r, (head, bits)) in passing.loans {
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
    fn values_go_in_the_order_of_the_arguments() {
        let mut f = Function::new("f", Signature::new(vec![], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let v: Vec<Value> = (0..4).map(|n| b.iconst(Type::I64, n)).collect();
        // Loans are taken first.
        let passing = Passing { numbers: vec![(8, v[0]), (11, v[1])], loans: vec![(10, (v[2], v[3]))] };
        let (shape, values) = passing.shape(7, true);
        assert_eq!(shape, direct::Shape { numbers: 0b1001, words: 0b100, number: true });
        assert_eq!(values, [v[0], v[2], v[3], v[1]]);
        assert_eq!(Passing::default().shape(7, false).0, direct::Shape::default());
        b.ret(&[]);
        b.finish();
    }
}
