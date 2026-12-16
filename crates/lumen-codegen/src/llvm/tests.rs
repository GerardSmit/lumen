use super::*;
use crate::{interp, *};

fn module() -> Option<Module> {
    match Module::new("test") {
        Ok(m) => Some(m),
        Err(e) if std::env::var_os("LUMEN_LLVM_LIB").is_none() => {
            eprintln!("LLVM optional: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

fn roundtrip(mut m: Module) -> Jit {
    m.optimize(Optimization::Speed).unwrap();
    let bc = m.bitcode().unwrap();
    assert!(bc.starts_with(b"BC\xc0\xde"));
    Module::from_bitcode(&bc).unwrap().jit().unwrap()
}

#[test]
fn address_parameters_follow_the_target_c_pointer_abi() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new(
        "offset",
        Signature::new(vec![Type::F64, Type::I64], vec![Type::F64]),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (delta, p) = (b.block_params(entry)[0], b.block_params(entry)[1]);
    let x = b.load(MemKind::F64, p, 8);
    let y = b.binary(BinaryOp::Fadd, x, delta);
    b.store(MemKind::F64, p, y, 0);
    b.ret(&[y]);
    b.finish();
    assert!(m.define_with_pointer_params("offset", &f, &[0]).is_err());
    assert!(m.define_with_pointer_params("offset", &f, &[2]).is_err());
    m.define_with_pointer_params("offset", &f, &[1]).unwrap();
    let ir = m.ir().unwrap();
    assert!(ir.contains("ptrtoint ptr"));
    let jit = roundtrip(m);
    let mut pair = [0.0, 3.25];
    // SAFETY: the C signature has a double and one pointer to two live doubles.
    let fun: extern "C" fn(f64, *mut f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("offset").unwrap()) };
    assert_eq!(fun(0.5, pair.as_mut_ptr()), 3.75);
    assert_eq!(pair, [3.75, 3.25]);
}

#[test]
fn vectors_and_unaligned_loads() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("vectors", Signature::new(vec![Type::I64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry)[0];
    let v = b.load(MemKind::V128, p, 1);
    let x = b.load(MemKind::I32S8, p, 1);
    let d = b.vsplat(Lane::I32, x);
    let sum = b.vector_binary(VectorOp::I32x4Add, v, d);
    let mask = b.vector_binary(VectorOp::I32x4Lt, sum, v);
    let chosen = b.vector_binary(VectorOp::And, sum, mask);
    let factor = b.f64const(2.5);
    let scale = b.vsplat(Lane::F64, factor);
    let floats = b.vector_binary(VectorOp::F64x2Mul, scale, scale);
    let y = b.vextract(Lane::F64, 1, floats);
    let z = b.convert(ConvOp::ToSintSat, Type::I32, y);
    b.store(MemKind::V128, p, chosen, 3);
    b.store(MemKind::I32U16, p, z, 0);
    let result = b.vextract(Lane::I32, 2, chosen);
    b.ret(&[result]);
    b.finish();
    m.define("vectors", &f).unwrap();
    let jit = roundtrip(m);
    let mut data = [0x82u8; 20];
    let mut env = interp::BufferEnv { mem: data.to_vec() };
    let expected = interp::run(&f, &mut env, &[0]).unwrap()[0];
    // SAFETY: the entry takes this live address as an i64, all accesses are inside data.
    let fun: extern "C" fn(u64) -> u32 =
        unsafe { std::mem::transmute(jit.address("vectors").unwrap()) };
    assert_eq!(u64::from(fun(data.as_mut_ptr() as usize as u64)), expected);
    assert_eq!(data.as_slice(), env.mem);
}

#[test]
fn float_min_max_and_saturation() {
    let Some(mut m) = module() else { return };
    for (name, op) in [("min", BinaryOp::Fmin), ("max", BinaryOp::Fmax)] {
        let mut f = Function::new(name, Signature::new(vec![Type::F64; 2], vec![Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let y = b.binary(op, args[0], args[1]);
        b.ret(&[y]);
        b.finish();
        m.define(name, &f).unwrap();
    }
    let mut f = Function::new("sat", Signature::new(vec![Type::F64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let x = b.convert(ConvOp::ToUintSat, Type::I32, x);
    b.ret(&[x]);
    b.finish();
    m.define("sat", &f).unwrap();
    let jit = roundtrip(m);
    // SAFETY: the matching LLVM signatures above use the host C ABI.
    let sat: extern "C" fn(f64) -> u32 =
        unsafe { std::mem::transmute(jit.address("sat").unwrap()) };
    for n in [f64::INFINITY, f64::NAN, -7.0, 0.25, 99.87, 5e20] {
        assert_eq!(sat(n), n as u32);
    }
    for (name, zero) in [("min", -0.0f64), ("max", 0.0)] {
        let fun: extern "C" fn(f64, f64) -> f64 =
            unsafe { std::mem::transmute(jit.address(name).unwrap()) };
        assert_eq!(fun(-0., 0.).to_bits(), zero.to_bits());
        assert_eq!(fun(0., -0.).to_bits(), zero.to_bits());
        assert!(fun(f64::NAN, 1.).is_nan() && fun(1., f64::NAN).is_nan());
    }
}

#[test]
fn relocatable_imports_trap_switch_and_multiple_results() {
    let Some(mut m) = module() else { return };
    let sig = Signature::new(vec![Type::I64], vec![Type::I64, Type::I32]);
    let mut f = Function::new("external", sig.clone());
    let target = f.import_function(sig, 37);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let zero = b.unary(UnaryOp::Eqz, x);
    b.trap_if(zero, 5);
    let sym = b.symbol_addr(4);
    let pair = b.call_fn(target, &[sym]).to_vec();
    let end = b.create_block();
    let r = b.append_block_param(end, Type::I64);
    b.jump(end, &[pair[0]]);
    b.switch_to_block(end);
    b.ret(&[r, pair[1]]);
    b.finish();
    m.define("external", &f).unwrap();
    let ir = m.ir().unwrap();
    for name in ["lumen_import_37", "lumen_symbol_4", "lumen_trap"] {
        assert!(ir.contains(name), "{ir}");
    }
    assert!(!m.object().unwrap().is_empty());
}

#[test]
fn rejected_definitions_leave_the_module_usable() {
    let Some(mut m) = module() else { return };
    let wrapper = |t| {
        let sig = Signature::new(vec![t], vec![t]);
        let mut f = Function::new("wrapper", sig.clone());
        let target = f.import_function(sig, 1);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let input = b.block_params(entry)[0];
        let out = b.call_fn(target, &[input]);
        b.ret(&out);
        b.finish();
        f
    };
    let f = wrapper(Type::F64);
    for symbol in [
        "",
        "a\0b",
        "llvm.sqrt",
        "lumen_symbol_0",
        "lumen_import_1",
        "lumen_trap",
    ] {
        assert!(m.define(symbol, &f).is_err());
        assert!(m.export_table(symbol).is_err());
    }
    m.define("first", &f).unwrap();
    assert!(m.define("first", &f).is_err());
    assert!(m.define("second", &wrapper(Type::I32)).is_err());
    m.verify().unwrap();
    assert_eq!(m.functions(), ["first"]);
    m.define("second", &f).unwrap();
    assert!(m.export_table("first").is_err());
    m.export_table("entries").unwrap();
    assert!(m.export_table("entries").is_err());
    assert!(m.define("entries", &f).is_err());
    let saved = Module::from_bitcode(&m.bitcode().unwrap()).unwrap();
    assert_eq!(saved.functions(), ["first", "second"]);
    assert!(saved.ir().unwrap().contains("@entries = constant [3 x"));
}

#[test]
fn malformed_result_types_are_rejected_before_lowering() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("bad", Signature::new(vec![], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    let x = b.iconst(Type::I32, 3);
    b.ret(&[]);
    b.finish();
    f.values[x.index()].ty = Type::F64;
    assert!(m.define("bad", &f).is_err());
    assert!(m.functions().is_empty());
}

#[test]
fn branch_args_and_loop() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("branch", Signature::new(vec![Type::I32], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let header = b.create_block();
    let count = b.append_block_param(header, Type::I32);
    let end = b.create_block();
    let r = b.append_block_param(end, Type::I32);
    let one = b.iconst(Type::I32, 1);
    let four = b.iconst(Type::I32, 4);
    b.br_table(x, &[(end, vec![one]), (end, vec![four])], (header, &[x]));
    b.switch_to_block(header);
    let sub = b.binary(BinaryOp::Isub, count, one);
    let more = b.icmp(IntCC::Sgt, sub, four);
    b.brif(more, header, &[sub], end, &[count]);
    b.switch_to_block(end);
    b.ret(&[r]);
    b.finish();
    m.define("branch", &f).unwrap();
    assert!(m.define("branch", &f).is_err());
    let ir = m.ir().unwrap();
    assert!(ir.contains("phi i32") && ir.contains("switch i32"));
    let jit = roundtrip(m);
    // SAFETY: above signature; keep jit alive for all calls.
    let fun: extern "C" fn(u32) -> u32 =
        unsafe { std::mem::transmute(jit.address("branch").unwrap()) };
    for x in 0..64 {
        let expected = interp::run(&f, &mut interp::BufferEnv { mem: vec![] }, &[x]).unwrap();
        assert_eq!(u64::from(fun(x as u32)), expected[0]);
    }
}

#[test]
fn integer_and_float_edge_cases() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("js", Signature::new(vec![Type::F64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let r = b.convert(ConvOp::ToJsInt32, Type::I32, x);
    b.ret(&[r]);
    b.finish();
    m.define("js", &f).unwrap();
    let mut g = Function::new("int", Signature::new(vec![Type::I64; 2], vec![Type::I64]));
    let mut b = FunctionBuilder::new(&mut g);
    let entry = b.create_entry_block();
    let (a, c) = (b.block_params(entry)[0], b.block_params(entry)[1]);
    let rem = b.binary(BinaryOp::Srem, a, c);
    let shift = b.binary(BinaryOp::Ishl, a, c);
    let rot = b.binary(BinaryOp::Rotr, rem, c);
    let pop = b.unary(UnaryOp::Popcnt, rot);
    let (sum, ov) = b.checked_binary(CheckedOp::IaddOv, shift, pop);
    let ov = b.convert(ConvOp::Uext, Type::I64, ov);
    let r = b.binary(BinaryOp::Bxor, sum, ov);
    b.ret(&[r]);
    b.finish();
    m.define("int", &g).unwrap();
    let jit = roundtrip(m);
    // SAFETY: both signatures match the functions defined above.
    let js: extern "C" fn(f64) -> u32 = unsafe { std::mem::transmute(jit.address("js").unwrap()) };
    let int: extern "C" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(jit.address("int").unwrap()) };
    let mut env = interp::BufferEnv { mem: vec![] };
    for x in [
        0.,
        -0.,
        -1.99,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -4_294_967_299.5,
        1e24,
        1e30,
    ] {
        assert_eq!(
            js(x) as u64,
            interp::run(&f, &mut env, &[x.to_bits()]).unwrap()[0]
        );
    }
    for a in [0, 1, 123, u64::MAX, 1 << 63, 0xabab_cdef_0000_1234] {
        for c in [1, 64, 127, 12345678, u64::MAX] {
            assert_eq!(int(a, c), interp::run(&g, &mut env, &[a, c]).unwrap()[0]);
        }
    }
    // Both signs and all binary64 exponents, including the NaN encoding.
    for exp in 0..=2047 {
        for sign in [0, 1 << 63] {
            let bits = sign | (exp << 52) | 0xabcde_f0123_457;
            assert_eq!(
                js(f64::from_bits(bits)) as u64,
                interp::run(&f, &mut env, &[bits]).unwrap()[0]
            );
        }
    }
}

#[test]
fn random_control_flow_matches_interpreter() {
    let Some(mut m) = module() else { return };
    const CASES: u64 = 64;
    for seed in 1..=CASES {
        let mut a = crate::tests::random_structured(seed);
        let mut b = crate::tests::random_graph(seed);
        if seed % 2 == 0 {
            opt::optimize(&mut a);
            opt::optimize(&mut b);
        }
        m.define(&format!("structured_{seed}"), &a).unwrap();
        m.define(&format!("graph_{seed}"), &b).unwrap();
    }
    let jit = roundtrip(m);
    for seed in 1..=CASES {
        let mut env = interp::BufferEnv { mem: vec![0; 8] };
        let a = crate::tests::random_structured(seed);
        let b = crate::tests::random_graph(seed);
        // SAFETY: the two generators have fixed signatures. The only memory
        // access in graph writes one u64 to the third argument.
        let structured: extern "C" fn(i64, f64) -> u64 =
            unsafe { std::mem::transmute(jit.address(&format!("structured_{seed}")).unwrap()) };
        let graph: extern "C" fn(u64, u64, u64) =
            unsafe { std::mem::transmute(jit.address(&format!("graph_{seed}")).unwrap()) };
        for (i, x) in [(3, 1.5_f64), (-7, -2.25), (1 << 40, 1e10), (0, f64::NAN)] {
            let expected = interp::run(&a, &mut env, &[i as u64, x.to_bits()]).unwrap()[0];
            assert_eq!(structured(i, x), expected, "structured {seed}, {i}, {x}");
            let mut out = 0_u64;
            graph(53, i as u64, std::ptr::addr_of_mut!(out) as usize as u64);
            interp::run(&b, &mut env, &[53, i as u64, 0]).unwrap();
            assert_eq!(out.to_le_bytes().as_slice(), env.mem, "graph {seed}, {i}");
        }
    }
}

#[test]
fn atomics_and_indirect_c_calls() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let Some(mut m) = module() else { return };
    let mut f = Function::new("atom", Signature::new(vec![Type::I64; 2], vec![Type::I32]));
    let add = f.import_function(atomics::signature(atomics::ADD32).unwrap(), atomics::ADD32);
    let cas = f.import_function(
        atomics::signature(atomics::COMPARE_EXCHANGE32).unwrap(),
        atomics::COMPARE_EXCHANGE32,
    );
    let sig = f.import_signature(Signature::new(vec![Type::I32; 2], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let params = b.block_params(entry).to_vec();
    let one = b.iconst(Type::I32, 1);
    let two = b.iconst(Type::I32, 2);
    let old = b.call_fn(add, &[params[0], one])[0];
    let swapped = b.call_fn(cas, &[params[0], two, one])[0];
    let r = b.call_indirect(sig, params[1], &[old, swapped])[0];
    b.ret(&[r]);
    b.finish();
    m.define("atom", &f).unwrap();
    let jit = roundtrip(m);
    extern "C" fn pair(x: u32, y: u32) -> u32 {
        (x << 16) | y
    }
    // SAFETY: matching C signatures and a live, aligned atomic.
    let atom: extern "C" fn(u64, u64) -> u32 =
        unsafe { std::mem::transmute(jit.address("atom").unwrap()) };
    for (initial, after) in [(1, 1), (12, 13)] {
        let n = AtomicU32::new(initial);
        assert_eq!(
            atom(
                n.as_ptr() as usize as u64,
                pair as *const () as usize as u64
            ),
            pair(initial, initial + 1)
        );
        assert_eq!(n.load(Ordering::SeqCst), after);
    }
}

#[test]
fn target_tuning_survives_bitcode_and_applies_to_new_definitions() {
    let Some(mut m) = module() else { return };
    let target = TargetSpec {
        triple: "armv6k-none-eabihf",
        cpu: "mpcore",
        features: "+vfp2",
    };
    assert!(m
        .set_target_spec(TargetSpec {
            features: "vfp2",
            ..target
        })
        .is_err());
    assert!(m
        .set_target_spec(TargetSpec {
            cpu: "a\0b",
            ..target
        })
        .is_err());
    let mut f = Function::new(
        "mul",
        Signature::new(vec![Type::F64, Type::F64], vec![Type::F64]),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let y = b.block_params(entry)[1];
    let z = b.binary(BinaryOp::Fmul, x, y);
    b.ret(&[z]);
    b.finish();
    m.define("before", &f).unwrap();
    if let Err(why) = m.set_target_spec(target) {
        eprintln!("optional ARM target unavailable: {why}");
        return;
    }
    m.define("after", &f).unwrap();
    assert!(m
        .set_target_spec(TargetSpec {
            cpu: "arm946e-s",
            ..target
        })
        .is_err());
    let bc = m.bitcode().unwrap();
    let restored = Module::from_bitcode(&bc).unwrap();
    let ir = restored.ir().unwrap();
    assert!(ir.contains(r#""target-cpu"="mpcore""#), "{ir}");
    assert!(ir.contains(r#""target-features"="+vfp2""#), "{ir}");
    for m in [m, restored] {
        let obj = m.object().unwrap();
        assert!(obj.starts_with(b"\x7fELF\x01"));
        assert!(!String::from_utf8_lossy(&obj).contains("__aeabi_dmul"));
    }
}

#[test]
fn bitcode_errors_and_cross_target_objects() {
    let Some(mut m) = module() else { return };
    assert!(Module::from_bitcode(b"not bitcode").is_err());
    assert!(m.set_target("no-such-target").is_err());
    let mut f = Function::new("square", Signature::new(vec![Type::I32], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let n = b.block_params(entry)[0];
    let result = b.binary(BinaryOp::Imul, n, n);
    b.ret(&[result]);
    b.finish();
    m.define("square", &f).unwrap();
    let neutral = m.bitcode().unwrap();
    for (triple, arch) in [
        ("armv5te-none-eabi", 40),
        ("armv6k-none-eabi", 40),
        ("mipsel-none-elf", 8),
        ("powerpc-none-elf", 20),
    ] {
        let mut m = Module::from_bitcode(&neutral).unwrap();
        if let Err(why) = m.set_target(triple) {
            // Many LLVM distributions are built with just the host target.
            eprintln!("{triple} unavailable: {why}");
            continue;
        }
        m.optimize(Optimization::Size).unwrap();
        let bitcode = m.bitcode().unwrap();
        let saved = Module::from_bitcode(&bitcode).unwrap();
        assert_eq!(saved.target(), m.target());
        if saved.host_triple() != saved.target().unwrap() {
            assert!(saved.jit().is_err());
        }
        let obj = m.object().unwrap();
        assert!(obj.starts_with(b"\x7fELF\x01"), "{triple}");
        let machine = [obj[18], obj[19]];
        let id = if obj[5] == 1 {
            u16::from_le_bytes(machine)
        } else {
            u16::from_be_bytes(machine)
        };
        assert_eq!(id, arch, "{triple}");
    }
}
