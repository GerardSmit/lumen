use lumen_codegen::*;
use std::time::Instant;
fn build(ops: usize) -> Function {
    let mut f = Function::reusing("x", Signature::new(vec![Type::I64], vec![Type::I64]));
    f.reserve(ops * 36);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    b.forward_blocks();
    let frame = b.block_params(entry)[0];
    let slots = b.declare_var(Type::I64);
    let s = b.load(MemKind::I64, frame, 8);
    b.def_var(slots, s);
    let vars: Vec<Variable> = (0..16).map(|_| b.declare_var(Type::F64)).collect();
    for &v in &vars { let k = b.f64const(1.0); b.def_var(v, k); }
    let h = b.func.import_function(Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]), 1);
    let exit = b.create_block();
    b.append_block_param(exit, Type::I64);
    b.head_block(exit);
    let fl = MemFlags::new(AliasClass(10));
    for k in 0..ops {
        let r = (k % 40) as i32 * 16;
        let (ok, slow, done) = (b.create_block(), b.create_block(), b.create_block());
        let s = b.use_var(slots);
        let tag = b.load_with(MemKind::I32U8, s, r, fl);
        let eight = b.iconst(Type::I32, 8);
        let c = b.icmp(IntCC::Eq, tag, eight);
        b.brif(c, ok, &[], slow, &[]);
        b.switch_to_block(ok);
        let p = b.load_with(MemKind::I64, s, r + 8, fl);
        let sh = b.load(MemKind::I32, p, 24);
        let want = b.iconst(Type::I32, 1000 + (k % 50) as i64);
        let c = b.icmp(IntCC::Eq, sh, want);
        let ok2 = b.create_block();
        b.brif(c, ok2, &[], slow, &[]);
        b.switch_to_block(ok2);
        let w = b.load(MemKind::I64, p, 48);
        let mask = b.iconst(Type::I64, 0x7ff0_0000_0000_0000);
        let m = b.binary(BinaryOp::Band, w, mask);
        let c = b.icmp(IntCC::Ne, m, mask);
        let ok3 = b.create_block();
        b.brif(c, ok3, &[], slow, &[]);
        b.switch_to_block(ok3);
        let x = b.convert(ConvOp::Bitcast, Type::F64, w);
        let y = b.use_var(vars[k % 16]);
        let z = b.binary(BinaryOp::Fadd, x, y);
        b.def_var(vars[(k + 3) % 16], z);
        b.store_with(MemKind::F64, s, z, r + 8, fl);
        let three = b.iconst(Type::I32, 3);
        b.store_with(MemKind::I32, s, three, r, fl);
        b.jump(done, &[]);
        b.switch_to_block(slow);
        b.mark_cold();
        let pc = b.iconst(Type::I32, k as i64);
        let st = b.call_fn(h, &[frame, pc])[0];
        let s2 = b.load(MemKind::I64, frame, 8);
        b.def_var(slots, s2);
        let out = b.create_block();
        let back = b.create_block();
        b.brif(st, out, &[], back, &[]);
        b.switch_to_block(out);
        let e = b.iconst(Type::I64, k as i64);
        b.jump(exit, &[e]);
        b.switch_to_block(back);
        let v = b.load(MemKind::F64, s2, r + 8);
        b.def_var(vars[(k + 3) % 16], v);
        b.jump(done, &[]);
        b.switch_to_block(done);
    }
    let zero = b.iconst(Type::I64, 0);
    b.jump(exit, &[zero]);
    b.switch_to_block(exit);
    let v = b.block_params(exit)[0];
    b.ret(&[v]);
    b.finish();
    f
}
fn main() {
    for ops in [20, 60, 300, 600] {
        let (mut best, mut n) = (u128::MAX, 0);
        for _ in 0..(200_000 / ops).min(4000) {
            let t = Instant::now();
            let f = build(ops);
            best = best.min(t.elapsed().as_nanos());
            n = f.insts.len();
            f.give_back();
        }
        println!("{ops} ops {n} insts: {:.1} ns/inst", best as f64 / n as f64);
    }
}
