//! Share tests of unknown words in large bodies. A test returns a boolean
//! or MISS. Only the caller knows which service or handler follows a miss.
use super::{borrowed, ir, words, Block, Function, FunctionBuilder, IntCC, Lower, Rules, Type, Value};
use crate::bytecode::CmpOp;
use lumen_codegen::Signature;

const MISS: i64 = 2;

#[derive(Clone, Copy)]
pub(super) enum Predicate {
    Truth(Rules),
    Numbers(CmpOp),
    TextEqual,
}

impl Predicate {
    fn id(self) -> u32 {
        use super::super::helpers;
        match self {
            // The library (hooks and boxed kinds) is shared by the module.
            // These are all the rules consulted by borrowed::truth.
            Self::Truth(rules) => {
                let key = [Rules::FALSY_ZERO, Rules::FALSY_NAN, Rules::FALSY_EMPTY_TEXT, Rules::FALSY_EMPTY_TABLE]
                    .into_iter().fold(0, |key, flag| key * 2 + u32::from(rules.has(flag)));
                helpers::TRUTH + key
            }
            Self::Numbers(op) => helpers::COMPARE_NUMBERS + op as u32,
            Self::TextEqual => helpers::EQUAL_TEXT,
        }
    }

    fn signature(self) -> Signature {
        use Type::{I32, I64};
        // A truth test takes the tag and slot address. Comparisons also
        // accept borrowed words, so they take both payloads by value.
        let args = if matches!(self, Self::Truth(_)) { vec![I32, I64] } else { vec![I32, I64, I32, I64] };
        Signature::new(args, vec![I32])
    }

    fn emit(self, f: &mut Function, library: &ir::Library) {
        let mut b = FunctionBuilder::new(f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        let (out, miss) = (b.create_block(), b.create_block());
        let answer = b.append_block_param(out, Type::I32);
        match self {
            Self::Truth(rules) => borrowed::truth(&mut b, p[1], p[0], library, rules, out, miss),
            Self::Numbers(op) => words::compare_numbers(&mut b, op, (p[0], p[1]), (p[2], p[3]), out, miss),
            Self::TextEqual => {
                let same = words::text_equal(&mut b, (p[0], p[1]), (p[2], p[3]), miss);
                b.jump(out, &[same]);
            }
        }
        b.switch_to_block(miss);
        let unknown = b.iconst(Type::I32, MISS);
        b.ret(&[unknown]);
        b.switch_to_block(out);
        b.ret(&[answer]);
        b.finish();
    }
}

impl Lower<'_, '_, '_> {
    /// The helper cannot invoke a service or release an owner. In
    /// particular a miss still leaves both words available to the caller.
    pub(super) fn test_predicate(&mut self, probe: Predicate, args: &[Value], miss: Block) -> Result<Value, String> {
        let id = probe.id();
        let helper = self.build.reference(&mut self.b, &mut self.refs, id, probe.signature(), |build, sig| {
            let mut f = Function::new("predicate", sig.clone());
            probe.emit(&mut f, &build.ir.library);
            let pointers: &[usize] = if matches!(probe, Predicate::Truth(_)) { &[1] } else { &[] };
            build.module.define_local(id, &f, pointers, &[], 0, true)
        })?;
        let answer = self.b.call_fn(helper, args)[0];
        let unknown = self.b.iconst(Type::I32, MISS);
        let known = self.b.icmp(IntCC::Ult, answer, unknown);
        self.b.guard(known, miss);
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_abi::dynamic as abi;
    use lumen_codegen::interp::{run, BufferEnv, Env};
    use std::collections::BTreeSet;

    fn function(probe: Predicate) -> Function {
        let mut f = Function::new("probe", probe.signature());
        probe.emit(&mut f, &ir::Library::default());
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    #[test]
    fn shared_truth_keeps_rules_separate_and_distinguishes_false_from_a_miss() {
        let mut ids = BTreeSet::new();
        for mask in 0..16 {
            let mut rules = Rules::default();
            for (i, flag) in [Rules::FALSY_ZERO, Rules::FALSY_NAN, Rules::FALSY_EMPTY_TEXT, Rules::FALSY_EMPTY_TABLE].into_iter().enumerate() {
                rules = if mask & (1 << i) != 0 { rules.with(flag) } else { rules.without(flag) };
            }
            let probe = Predicate::Truth(rules);
            assert!(ids.insert(probe.id()));
            let f = function(probe);
            let mut env = BufferEnv { mem: vec![0; 256] };
            for (tag, bits, answer) in [
                (abi::NIL, 7, 0), (abi::BOOL, 1, 1), (abi::INT, 0, u64::from(mask & 1 == 0)),
                (abi::NUM, f64::NAN.to_bits(), u64::from(mask & 3 != 3)),
                (abi::SHORT, 0, u64::from(mask & 4 == 0)), (abi::TEXT, 0, 2),
            ] {
                env.store(32 + u64::from(abi::AUX_OFFSET), 4, u64::from(abi::TEXT_SYMBOL));
                env.store(32 + u64::from(abi::BITS_OFFSET), 8, bits);
                assert_eq!(run(&f, &mut env, &[u64::from(tag), 32]).unwrap(), [answer]);
            }
        }
    }

    #[test]
    fn shared_comparisons_leave_inexact_pairs_and_unrelated_words_to_the_caller() {
        let mut env = BufferEnv { mem: vec![] };
        let mut compare = |probe, a: u32, x, b: u32, y| {
            run(&function(probe), &mut env, &[u64::from(a), x, u64::from(b), y]).unwrap()[0]
        };
        let less = Predicate::Numbers(CmpOp::Lt);
        let big = 1u64 << 55;
        assert_eq!(compare(less, abi::INT, big, abi::INT, big + 1), 1);
        assert_eq!(compare(less, abi::INT, big, abi::NUM, 1f64.to_bits()), 2);
        assert_eq!(compare(less, abi::NUM, 1f64.to_bits(), abi::INT, 0), 0);
        assert_eq!(compare(less, abi::INT, 0, abi::NUM, 1f64.to_bits()), 1);
        assert_eq!(compare(Predicate::TextEqual, abi::SHORT, 0, abi::SHORT, 0), 1);
        assert_eq!(compare(Predicate::TextEqual, abi::SHORT, 0, abi::INT, 0), 2);
    }
}
