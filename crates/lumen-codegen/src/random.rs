//! Seeded random programs for differential tests, shared with the backends built on this IR.

use crate::*;

/// A random structured program over two I64 and two F64 variables per class pair: straight
/// code with overlapping temporaries, diamonds and small counted loops; returns an I64 digest.
pub fn random_structured(seed: u64) -> Function {
    struct R(u64);
    impl R {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }
    fn stmts(b: &mut FunctionBuilder, r: &mut R, iv: &[Variable], fv: &[Variable], depth: u32) {
        for _ in 0..2 + r.below(4) {
            match r.below(if depth < 3 { 6 } else { 4 }) {
                0 | 1 => {
                    let mut temps = vec![b.use_var(iv[r.below(4) as usize])];
                    for _ in 0..1 + r.below(5) {
                        let x = temps[r.below(temps.len() as u64) as usize];
                        let y = if r.below(3) == 0 {
                            b.iconst(Type::I64, r.below(1000) as i64 - 500)
                        } else {
                            b.use_var(iv[r.below(4) as usize])
                        };
                        let op = [BinaryOp::Iadd, BinaryOp::Isub, BinaryOp::Imul, BinaryOp::Bxor, BinaryOp::Band]
                            [r.below(5) as usize];
                        temps.push(b.binary(op, x, y));
                    }
                    let last = *temps.last().unwrap();
                    let other = temps[r.below(temps.len() as u64) as usize];
                    let v = b.binary(BinaryOp::Bxor, last, other);
                    b.def_var(iv[r.below(4) as usize], v);
                }
                2 => {
                    let x = b.use_var(fv[r.below(2) as usize]);
                    let y = b.use_var(fv[r.below(2) as usize]);
                    let op = [BinaryOp::Fadd, BinaryOp::Fsub, BinaryOp::Fmul][r.below(3) as usize];
                    let t = b.binary(op, x, y);
                    let half = b.f64const(0.5);
                    let t2 = b.binary(BinaryOp::Fmul, t, half);
                    let i0 = b.use_var(iv[0]);
                    let i = b.convert(ConvOp::FromSint, Type::F64, i0);
                    let t3 = b.binary(BinaryOp::Fadd, t2, i);
                    b.def_var(fv[r.below(2) as usize], t3);
                }
                3 => {
                    let f = b.use_var(fv[r.below(2) as usize]);
                    let i = b.convert(ConvOp::ToSintSat, Type::I64, f);
                    let x = b.use_var(iv[r.below(4) as usize]);
                    let v = b.binary(BinaryOp::Iadd, i, x);
                    b.def_var(iv[r.below(4) as usize], v);
                }
                4 => {
                    let x = b.use_var(iv[r.below(4) as usize]);
                    let y = b.use_var(iv[r.below(4) as usize]);
                    let c = b.icmp(IntCC::Slt, x, y);
                    let (t, e, j) = (b.create_block(), b.create_block(), b.create_block());
                    b.brif(c, t, &[], e, &[]);
                    b.seal_block(t);
                    b.seal_block(e);
                    b.switch_to_block(t);
                    stmts(b, r, iv, fv, depth + 1);
                    b.jump(j, &[]);
                    b.switch_to_block(e);
                    stmts(b, r, iv, fv, depth + 1);
                    b.jump(j, &[]);
                    b.seal_block(j);
                    b.switch_to_block(j);
                }
                _ => {
                    let counter = b.declare_var(Type::I64);
                    let zero = b.iconst(Type::I64, 0);
                    b.def_var(counter, zero);
                    let (h, body, exit) = (b.create_block(), b.create_block(), b.create_block());
                    b.jump(h, &[]);
                    b.switch_to_block(h);
                    let c = b.use_var(counter);
                    let n = b.iconst(Type::I64, 1 + r.below(5) as i64);
                    let more = b.icmp(IntCC::Slt, c, n);
                    b.brif(more, body, &[], exit, &[]);
                    b.seal_block(body);
                    b.switch_to_block(body);
                    stmts(b, r, iv, fv, depth + 1);
                    let c = b.use_var(counter);
                    let one = b.iconst(Type::I64, 1);
                    let c1 = b.binary(BinaryOp::Iadd, c, one);
                    b.def_var(counter, c1);
                    b.jump(h, &[]);
                    b.seal_block(h);
                    b.seal_block(exit);
                    b.switch_to_block(exit);
                }
            }
        }
    }
    let mut f = Function::new("structured", Signature::new(vec![Type::I64, Type::F64], vec![Type::I64]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let iv: Vec<Variable> = (0..4).map(|_| b.declare_var(Type::I64)).collect();
    let fv: Vec<Variable> = (0..2).map(|_| b.declare_var(Type::F64)).collect();
    for (k, &v) in iv.iter().enumerate() {
        let c = b.iconst(Type::I64, k as i64 * 977 + 1);
        let x = b.binary(BinaryOp::Imul, p[0], c);
        b.def_var(v, x);
    }
    for &v in &fv {
        b.def_var(v, p[1]);
    }
    let mut r = R(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    stmts(&mut b, &mut r, &iv, &fv, 0);
    let mut acc = b.use_var(iv[0]);
    for &v in &iv[1..] {
        let x = b.use_var(v);
        acc = b.binary(BinaryOp::Bxor, acc, x);
    }
    for &v in &fv {
        let x = b.use_var(v);
        let i = b.convert(ConvOp::ToSintSat, Type::I64, x);
        acc = b.binary(BinaryOp::Iadd, acc, i);
    }
    b.ret(&[acc]);
    b.seal_all_blocks();
    b.finish();
    f
}

/// A random control-flow graph, loops with several entries included: every block mixes its
/// number into an accumulator and branches on it, until the fuel runs out. `f(fuel, seed, out)`
/// stores the accumulator.
pub fn random_graph(seed: u64) -> Function {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut pick = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let mut f = Function::new("graph", Signature::new(vec![Type::I64; 3], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    let vars = [Type::I64, Type::I64, Type::I64].map(|ty| b.declare_var(ty));
    let [fuel, acc, last] = vars;
    b.def_var(fuel, args[0]);
    b.def_var(acc, args[1]);
    b.def_var(last, args[1]);
    let blocks: Vec<_> = (0..2 + pick(14)).map(|_| b.create_block()).collect();
    let exit = b.create_block();
    let first = blocks[pick(blocks.len())];
    b.jump(first, &[]);
    for (k, &block) in blocks.iter().enumerate() {
        b.switch_to_block(block);
        let one = b.iconst(Type::I64, 1);
        let left = b.use_var(fuel);
        let left = b.binary(BinaryOp::Isub, left, one);
        b.def_var(fuel, left);
        let (x, y) = (b.use_var(acc), b.use_var(last));
        let m = b.iconst(Type::I64, 31 + k as i64);
        let z = b.binary(BinaryOp::Imul, x, m);
        let z = b.binary(BinaryOp::Iadd, z, y);
        b.def_var(acc, z);
        if pick(3) == 0 {
            b.def_var(last, x);
        }
        let zero = b.iconst(Type::I64, 0);
        let go = b.create_block();
        let more = b.icmp(IntCC::Sgt, left, zero);
        b.brif(more, go, &[], exit, &[]);
        b.switch_to_block(go);
        let shift = b.iconst(Type::I64, 7);
        let h = b.binary(BinaryOp::Ushr, z, shift);
        let mut target = || blocks[pick(blocks.len())];
        match k % 3 {
            0 => {
                let t = target();
                b.jump(t, &[]);
            }
            1 => {
                let bit = b.binary(BinaryOp::Band, h, one);
                let c = b.icmp(IntCC::Ne, bit, zero);
                let (t, e) = (target(), target());
                b.brif(c, t, &[], e, &[]);
            }
            _ => {
                let three = b.iconst(Type::I64, 3);
                let low = b.binary(BinaryOp::Band, h, three);
                let low = b.convert(ConvOp::Wrap, Type::I32, low);
                let targets = [target(), target(), target()];
                let default = target();
                b.br_table(low, &targets.map(|t| (t, Vec::new())), (default, &[]));
            }
        }
    }
    b.switch_to_block(exit);
    let z = b.use_var(acc);
    b.store(MemKind::I64, args[2], z, 0);
    b.ret(&[]);
    b.seal_all_blocks();
    b.finish();
    f
}
