use super::*;
use lumen_codegen::{interp, *};

pub(crate) fn module() -> Option<Module> {
    match Module::new("test") {
        Ok(m) => Some(m),
        Err(e) if std::env::var_os("LUMEN_LLVM_LIB").is_none() => {
            eprintln!("LLVM optional: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

// Darwin can wrap the bitstream. LLVM records its offset and length in little-endian words.
fn has_bitcode_magic(bytes: &[u8]) -> bool {
    const MAGIC: &[u8] = b"BC\xc0\xde";
    if bytes.starts_with(MAGIC) { return true; }
    if bytes.len() < 16 || !bytes.starts_with(b"\xde\xc0\x17\x0b") { return false; }
    let offset = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let length = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    offset >= 16 && bytes.get(offset..).and_then(|b| b.get(..length)).is_some_and(|b| b.starts_with(MAGIC))
}

#[test]
fn bitcode_magic_follows_the_wrapper_offset_and_size() {
    let mut wrapped = [0; 28];
    wrapped[..4].copy_from_slice(b"\xde\xc0\x17\x0b");
    wrapped[8..12].copy_from_slice(&24u32.to_le_bytes());
    wrapped[12..16].copy_from_slice(&4u32.to_le_bytes());
    wrapped[24..].copy_from_slice(b"BC\xc0\xde");
    assert!(has_bitcode_magic(&wrapped[24..]));
    assert!(has_bitcode_magic(&wrapped));
    assert!(!has_bitcode_magic(&wrapped[..27]));
    wrapped[12] = 3;
    assert!(!has_bitcode_magic(&wrapped));
    wrapped[12] = 4;
    wrapped[8] = 20;
    assert!(!has_bitcode_magic(&wrapped));
}

fn roundtrip(mut m: Module) -> Jit {
    m.optimize(Optimization::Speed).unwrap();
    let bc = m.bitcode().unwrap();
    assert!(has_bitcode_magic(&bc));
    Module::from_bitcode(&bc).unwrap().jit().unwrap()
}

#[test]
fn generated_calls_have_a_location_when_line_tables_are_enabled() {
    let Some(mut m) = module() else { return };
    m.line_tables("example.lum").unwrap();
    let sig = Signature::new(vec![Type::I32], vec![Type::I32]);
    let mut callee = Function::new("identity", sig.clone());
    let mut b = FunctionBuilder::new(&mut callee);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    b.set_source(3, 5);
    b.ret(&[x]);
    b.finish();
    m.define_local(1, &callee, &[], &[], 0, false).unwrap();

    let mut caller = Function::new("caller", sig.clone());
    let target = caller.import_function(sig, 1);
    let mut b = FunctionBuilder::new(&mut caller);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    b.set_source(11, 4);
    let y = b.call_fn(target, &[x])[0];
    b.set_source(0, 0);
    let z = b.call_fn(target, &[y])[0];
    b.ret(&[z]);
    b.finish();
    m.define("caller", &caller).unwrap();
    m.verify().unwrap();
    let ir = m.ir().unwrap();
    let calls: Vec<_> = ir.lines().filter(|s| s.contains("call i32 @lumen_local_1(")).collect();
    assert_eq!(calls.len(), 2, "{ir}");
    for (call, line) in calls.iter().zip([11, 0]) {
        let (_, id) = call.split_once("!dbg ").expect("call has no location");
        assert!(ir.contains(&format!("{id} = !DILocation(line: {line},")), "{ir}");
    }
    m.optimize(Optimization::Size).unwrap();
    Module::from_bitcode(&m.bitcode().unwrap()).unwrap().verify().unwrap();
}

#[test]
fn restored_module_can_declare_and_call_a_word_local() {
    let Some(base) = module() else { return };
    let mut m = Module::from_bitcode(&base.bitcode().unwrap()).unwrap();
    let sig = Signature::new(vec![Type::F64], vec![Type::F64]);
    let mut callee = Function::new("word", sig.clone());
    let mut b = FunctionBuilder::new(&mut callee);
    let entry = b.create_entry_block();
    let input = b.block_params(entry)[0];
    let word = b.convert(ConvOp::ToInt32Modulo, Type::I32, input);
    let result = b.convert(ConvOp::FromUint, Type::F64, word);
    b.ret(&[result]);
    b.finish();
    m.declare_scalar(7, &mut callee).unwrap();
    assert_eq!(callee.sig, Signature::new(vec![Type::I32], vec![Type::I32]));
    let mut caller = Function::new("caller", sig.clone());
    let target = caller.import_function(sig, 7);
    let mut b = FunctionBuilder::new(&mut caller);
    let entry = b.create_entry_block();
    let input = b.block_params(entry)[0];
    let values = b.call_fn(target, &[input]);
    b.ret(&values);
    b.finish();
    m.define("caller", &caller).unwrap();
    m.define_local(7, &callee, &[], &[], 0, false).unwrap();
    m.verify().unwrap();
}

#[test]
fn condition_only_results_keep_their_llvm_flag_type() {
    for shared in [false, true] {
        let Some(mut m) = module() else { return };
        let mut f = Function::new("flags", Signature::new(vec![Type::I32, Type::I32, Type::F64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry).to_vec();
        let (sum, overflow) = b.checked_binary(CheckedOp::IaddOv, args[0], args[1]);
        b.trap_if(overflow, 3);
        let zero = b.f64const(0.0);
        let positive = b.fcmp(FloatCC::Gt, args[2], zero);
        let selected = b.select(positive, if shared { positive } else { sum }, args[0]);
        let less = b.icmp(IntCC::Slt, args[0], args[1]);
        let yes = b.create_block();
        let no = b.create_block();
        let value = b.append_block_param(yes, Type::I32);
        b.brif(less, yes, &[if shared { less } else { selected }], no, &[]);
        b.switch_to_block(yes);
        b.ret(&[value]);
        b.switch_to_block(no);
        let empty = b.unary(UnaryOp::Eqz, selected);
        let result = b.select(empty, args[1], sum);
        b.ret(&[result]);
        b.finish();
        m.define("flags", &f).unwrap();
        let ir = m.ir().unwrap();
        assert_eq!(ir.matches("zext i1 ").count(), if shared { 2 } else { 0 }, "{ir}");
        if !shared { assert!(!ir.contains("icmp ne i32"), "{ir}"); }
    }
}

#[test]
fn branch_weights_follow_the_cold_successor() {
    for cold in [[true, false], [false, true], [true, true], [false, false]] {
        let Some(mut m) = module() else { return };
        let mut f = Function::new("paths", Signature::new(vec![Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let cond = b.block_params(entry)[0];
        let paths = [b.create_block(), b.create_block()];
        b.brif(cond, paths[0], &[], paths[1], &[]);
        for (i, path) in paths.into_iter().enumerate() {
            b.switch_to_block(path);
            if cold[i] { b.mark_cold(); }
            let answer = b.iconst(Type::I32, i as i64);
            b.ret(&[answer]);
        }
        b.finish();
        m.define("paths", &f).unwrap();
        m.verify().unwrap();
        let ir = m.ir().unwrap();
        assert_eq!(ir.contains("!prof"), cold[0] != cold[1]);
        if cold[0] != cold[1] {
            let weights = if cold[0] { "i32 1, i32 100" } else { "i32 100, i32 1" };
            assert!(ir.contains(weights), "{ir}");
        }
    }
}

#[test]
fn length_ranges_describe_the_load_before_extension() {
    use MemKind::*;
    let narrow = Some("!{i32 0, i32 -2147483648}");
    // The limit 2^40 itself must be inside LLVM's half-open interval.
    let wide = Some("!{i64 0, i64 1099511627777}");
    let cases = [
        (I32, true, narrow), (I64U32, true, narrow), (I64S32, true, narrow), (I64, true, wide),
        (I32, false, None), (I64U32, false, None), (I64, false, None),
        (I32U8, true, None), (I64S16, true, None),
        (F32, true, None), (F64, true, None), (V128, true, None),
    ];
    let mut f = Function::new("lengths", Signature::new(vec![Type::I64], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry)[0];
    for (k, (kind, marked, _)) in cases.into_iter().enumerate() {
        let flags = MemFlags::new(AliasClass::BYTES).readonly();
        let at = k as i32 * 16;
        let x = b.load_with(kind, p, at, if marked { flags.length() } else { flags });
        b.store(kind, p, x, at + 256);
    }
    b.ret(&[]);
    b.finish();
    for target in [None, Some("armv7-none-eabi")] {
        let Some(mut m) = module() else { return };
        if let Some(triple) = target {
            if let Err(why) = m.set_target(triple) {
                eprintln!("{triple} unavailable: {why}");
                continue;
            }
        }
        m.define_with_pointer_params("lengths", &f, &[0]).unwrap();
        m.verify().unwrap();
        let ir = m.ir().unwrap();
        let mut loads = ir.lines().filter(|l| l.contains(" = load "));
        for (_, _, expected) in cases {
            let line = loads.next().unwrap();
            assert!(line.contains("!tbaa") && line.contains("!invariant.load"), "{line}");
            let range = line.split_once("!range !").map(|(_, rest)| {
                let id = rest.split(|c: char| !c.is_ascii_digit()).next().unwrap();
                let prefix = format!("!{id} = ");
                ir.lines().find_map(|l| l.strip_prefix(prefix.as_str())).unwrap()
            });
            assert_eq!(range, expected, "{line}");
        }
        assert!(loads.next().is_none());
        assert!(ir.contains("zext i32") && ir.contains("sext i32"), "{ir}");
        assert!(ir.lines().filter(|l| l.contains("!range")).all(|l| l.contains(" = load ")));
    }
}

/// Every difference folds to zero where the parts of a value lie in memory as its order says.
#[test]
fn halves_and_bytes_lie_in_order_on_every_target() {
    use lumen_codegen::BinaryOp::*;
    let mut f = Function::new("differences", Signature::new(vec![Type::I64], vec![Type::I64]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let to = b.block_params(entry)[0];
    let x = b.iconst(Type::I64, 0x0807_0605_0403_0201);
    let part = |b: &mut FunctionBuilder<'_>, from: i64, bits: i64| {
        let (from, mask) = (b.iconst(Type::I64, from), b.iconst(Type::I64, (1 << bits) - 1));
        let high = b.binary(Ushr, x, from);
        b.binary(Band, high, mask)
    };
    let mut pairs = Vec::new();
    b.store_halves(to, x, 0);
    for (at, from) in [(0, 0), (4, 32)] { pairs.push((b.load(MemKind::I64U32, to, at), part(&mut b, from, 32))); }
    b.store_bytes(to, x, 16);
    for (at, from) in [(16, 0), (17, 8), (23, 56)] { pairs.push((b.load(MemKind::I64U8, to, at), part(&mut b, from, 8))); }
    let flags = MemFlags::DEFAULT.holds(lumen_codegen::Holds::Bytes);
    pairs.push((b.load_with(MemKind::I64U32, to, 17, flags), part(&mut b, 8, 32)));
    let halves = [0x0403_0201, 0x0807_0605].map(|half| b.iconst(Type::I32, half));
    b.store(MemKind::I32, to, halves[0], 32);
    b.store(MemKind::I32, to, halves[1], 36);
    pairs.push((b.load_halves(to, 32), x));
    let mut all = b.iconst(Type::I64, 0);
    for (found, wanted) in pairs {
        let differs = b.binary(Bxor, found, wanted);
        all = b.binary(Bor, all, differs);
    }
    b.ret(&[all]);
    b.finish();
    let targets = [
        (None, true), (Some("powerpc-none-elf"), false), (Some("mips64-none-elf"), false), (Some("m68k-none-elf"), false),
        (Some("aarch64_be-none-elf"), false), (Some("mipsel-none-elf"), true), (Some("armv7-none-eabi"), true), (Some("wasm32-unknown-unknown"), true),
    ];
    for (target, little) in targets {
        let Some(mut m) = module() else { return };
        if let Some(Err(why)) = target.map(|triple| m.set_target(triple)) {
            eprintln!("{target:?} unavailable: {why}");
            continue;
        }
        assert_eq!(m.little_endian(), little, "{target:?}");
        m.define_with_pointer_params("differences", &f, &[0]).unwrap();
        m.optimize(Optimization::Speed).unwrap();
        let ir = m.ir().unwrap();
        assert!(ir.contains("ret i64 0"), "{target:?}: {ir}");
    }
    // Code from before the target is known holds for each of them.
    for (target, _) in targets {
        let (Some(mut m), Some(triple)) = (module(), target) else { continue };
        m.define_with_pointer_params("differences", &f, &[0]).unwrap();
        m.optimize(Optimization::Speed).unwrap();
        if m.set_target(triple).is_err() { continue; }
        m.optimize(Optimization::Speed).unwrap();
        let ir = m.ir().unwrap();
        assert!(ir.contains("ret i64 0"), "{triple}: {ir}");
    }
}

#[test]
fn accesses_say_when_their_address_can_be_any() {
    let mut f = Function::new("accesses", Signature::new(vec![Type::I64], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let at = b.block_params(entry)[0];
    let x = b.load(MemKind::I32, at, 4);
    b.store(MemKind::I32, at, x, 8);
    let y = b.load(MemKind::I64, at, 16);
    b.store_bytes(at, y, 24);
    let z = b.load_with(MemKind::F64, at, 32, MemFlags::DEFAULT.loose());
    b.store(MemKind::F64, at, z, 40);
    let short = b.load(MemKind::I32U16, at, 48);
    b.store(MemKind::I32U16, at, short, 50);
    b.ret(&[]);
    b.finish();
    for (aligned, wanted) in [(false, [1; 8]), (true, [4, 4, 4, 1, 1, 4, 2, 2])] {
        let Some(mut m) = module() else { return };
        m.set_target(&m.host_triple()).unwrap();
        if aligned { m.aligned_memory(); }
        m.define("accesses", &f).unwrap();
        let ir = m.ir().unwrap();
        let found: Vec<u32> = ir.lines().filter_map(|l| l.split_once(", align ")?.1.split(',').next()?.parse().ok()).collect();
        assert_eq!(found, wanted, "{ir}");
    }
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
    assert!(ir.contains("getelementptr") && !ir.contains("ptrtoint ptr"), "{ir}");
    let jit = roundtrip(m);
    let mut pair = [0.0, 3.25];
    // SAFETY: the C signature has a double and one pointer to two live doubles.
    let fun: extern "C" fn(f64, *mut f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("offset").unwrap()) };
    assert_eq!(fun(0.5, pair.as_mut_ptr()), 3.75);
    assert_eq!(pair, [3.75, 3.25]);
}

#[test]
fn address_reuse_requires_dominance_and_preserves_every_memory_access() {
    for shared in [false, true] {
        let Some(mut m) = module() else { return };
        let mut f = Function::new("paths", Signature::new(vec![Type::I64, Type::I32], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (base, cond) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let start = if shared { Some(b.load(MemKind::I64, base, 8)) } else { None };
        let paths = [b.create_block(), b.create_block()];
        b.brif(cond, paths[0], &[], paths[1], &[]);
        for path in paths {
            b.switch_to_block(path);
            let value = start.unwrap_or_else(|| b.load(MemKind::I64, base, 8));
            b.store(MemKind::I64, base, value, 8);
            let fresh = b.load(MemKind::I64, base, 8);
            b.ret(&[fresh]);
        }
        b.finish();
        m.define_with_pointer_params("paths", &f, &[0]).unwrap();
        let ir = m.ir().unwrap();
        assert_eq!(ir.matches("getelementptr").count(), if shared { 1 } else { 2 }, "{ir}");
        assert_eq!(ir.matches("load i64").count(), if shared { 3 } else { 4 }, "{ir}");
        assert_eq!(ir.matches("store i64").count(), 2, "{ir}");
    }
}

#[test]
fn flags_combine_as_bits_but_arbitrary_masks_remain_words() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("flags", Signature::new(vec![Type::I32; 3], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    let lt = b.icmp(IntCC::Slt, args[0], args[1]);
    let eq = b.icmp(IntCC::Eq, args[0], args[1]);
    let either = b.binary(BinaryOp::Bor, lt, eq);
    let both = b.binary(BinaryOp::Bxor, either, eq);
    let masked = b.binary(BinaryOp::Band, both, args[2]);
    b.ret(&[masked]);
    b.finish();
    m.define("flags", &f).unwrap();
    let ir = m.ir().unwrap();
    assert!(ir.contains("or i1 ") && ir.contains("xor i1 ") && ir.contains("and i32 "), "{ir}");
    assert_eq!(ir.matches("zext i1 ").count(), 1, "{ir}");
    let jit = roundtrip(m);
    // SAFETY: the definition accepts three i32 arguments and returns one i32.
    let flags: extern "C" fn(i32, i32, i32) -> i32 = unsafe { std::mem::transmute(jit.address("flags").unwrap()) };
    assert_eq!(flags(-2, 1, 2), 0);
    assert_eq!(flags(-2, 1, 3), 1);
    assert_eq!(flags(1, 1, -1), 0);
}

#[test]
fn private_numeric_calls_and_hidden_frame_follow_the_target() {
    for targeted in [false, true] {
        let Some(mut m) = module() else { return };
        if targeted {
            m.set_target(&m.host_triple()).unwrap();
        }
        let sig = Signature::new(
            vec![Type::F32, Type::F32, Type::F32, Type::I64, Type::F32],
            vec![Type::F32; 3],
        );
        let mut internal = sig.clone();
        internal.params.push(Type::I64);
        let mut helper = Function::new("helper", internal);
        let mut b = FunctionBuilder::new(&mut helper);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        let mut values = Vec::new();
        for (i, &v) in p[..3].iter().enumerate() {
            let at = i as i32 * 4;
            let x = b.load(MemKind::F32, p[3], at);
            let scaled = b.binary(BinaryOp::Fmul, x, p[4]);
            let sum = b.binary(BinaryOp::Fadd, v, scaled);
            b.store(MemKind::F32, p[5], sum, at);
            values.push(b.load(MemKind::F32, p[5], at));
        }
        b.ret(&values);
        b.finish();
        for invalid in [&[(0, 0)][..], &[(0, 4)], &[(4, 2)], &[(0, 3), (2, 1)]] {
            assert!(m.define_local(1, &helper, &[3], invalid, 12, true).is_err());
        }
        assert!(m.define_local(1, &helper, &[5], &[], 12, true).is_err());
        m.define_local(1, &helper, &[3], &[(0, 3)], 12, true).unwrap();

        let mut caller = Function::new("advance", Signature::new(
            vec![Type::I64, Type::I64, Type::F32], vec![],
        ));
        let fun = caller.import_function(sig, 1);
        let mut b = FunctionBuilder::new(&mut caller);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        let mut args = (0..3).map(|i| b.load(MemKind::F32, p[0], i * 4)).collect::<Vec<_>>();
        args.extend([p[1], p[2]]);
        let values = b.call_fn(fun, &args);
        for (i, &v) in values.iter().enumerate() {
            b.store(MemKind::F32, p[0], v, i as i32 * 4);
        }
        b.ret(&[]);
        b.finish();
        m.define_with_pointer_params("advance", &caller, &[0, 1]).unwrap();
        assert_eq!(m.functions(), ["advance"]);
        let ir = m.ir().unwrap();
        assert!(ir.contains("noinline") && ir.contains("alloca i8"), "{ir}");
        assert_eq!(ir.contains("<3 x float>"), m.register_vectors(), "{ir}");
        assert!(!ir.contains("<4 x float>"), "{ir}");
        let jit = roundtrip(m);
        // SAFETY: two consecutive buffers of three native floats, followed by a float.
        let advance: extern "C" fn(*mut f32, *const f32, f32) =
            unsafe { std::mem::transmute(jit.address("advance").unwrap()) };
        let mut p = [1.0, -2.0, 3.0, -58.0];
        let velocity = [1.0, 8.0, -4.0];
        advance(p.as_mut_ptr(), velocity.as_ptr(), 0.25);
        assert_eq!(p, [1.25, 0.0, 2.0, -58.0]);
    }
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
    m.set_target(&m.host_triple()).unwrap();
    min_max_and_saturation(m);
    let Some(m) = module() else { return };
    let ir = min_max_and_saturation(m);
    assert!(!ir.contains("llvm.minimum") && !ir.contains("llvm.maximum"));
}

fn min_max_and_saturation(mut m: Module) -> String {
    for (name, op) in [("min", BinaryOp::Fmin), ("max", BinaryOp::Fmax)] {
        let mut f = Function::new(name, Signature::new(vec![Type::F64; 2], vec![Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let y = b.binary(op, args[0], args[1]);
        b.ret(&[y]);
        b.finish();
        m.define(name, &f).unwrap();
        // The same with a constant on either side.
        for (side, limit) in [("right", 1.5), ("left", -1.5), ("zero", -0.0)] {
            let name = format!("{name}_{side}");
            let mut f = Function::new(&name, Signature::new(vec![Type::F64], vec![Type::F64]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let x = b.block_params(entry)[0];
            let k = b.f64const(limit);
            let y = if side == "left" { b.binary(op, k, x) } else { b.binary(op, x, k) };
            b.ret(&[y]);
            b.finish();
            m.define(&name, &f).unwrap();
        }
    }
    let mut f = Function::new("sat", Signature::new(vec![Type::F64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let x = b.convert(ConvOp::ToUintSat, Type::I32, x);
    b.ret(&[x]);
    b.finish();
    m.define("sat", &f).unwrap();
    let ir = m.ir().unwrap();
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
        for (nan, x) in [(f64::NAN, 1.), (f64::NAN, 0.), (f64::NAN, f64::NAN)] {
            assert!(fun(nan, x).is_nan() && fun(x, nan).is_nan());
        }
        let pick = if name == "min" { f64::min } else { f64::max };
        for x in [f64::NEG_INFINITY, -2.0, 3.0, f64::INFINITY] {
            for y in [f64::NEG_INFINITY, -2.0, 0.0, -0.0, 3.0, f64::INFINITY] {
                assert_eq!((fun(x, y), fun(y, x)), (pick(x, y), pick(x, y)));
            }
        }
        assert_eq!((fun(0., 0.).to_bits(), fun(-0., -0.).to_bits()), (0, (-0.0f64).to_bits()));
        for (side, limit) in [("right", 1.5), ("left", -1.5), ("zero", -0.0)] {
            let one: extern "C" fn(f64) -> f64 =
                unsafe { std::mem::transmute(jit.address(&format!("{name}_{side}")).unwrap()) };
            assert!(one(f64::NAN).is_nan());
            for x in [f64::NEG_INFINITY, -2.0, -1.5, -0.0, 0.0, 1.0, 1.5, 7.0, f64::INFINITY] {
                assert_eq!(one(x).to_bits(), fun(x, limit).to_bits(), "{name} of {x} and {limit}");
            }
        }
    }
    ir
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
        "lumen_local_1",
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

#[cfg(feature = "loop-simd")]
fn recurrence(width: usize, chained: bool) -> Function {
    let mut f = Function::new(
        "state",
        Signature::new(vec![Type::I32, Type::F32, Type::F32, Type::F32, Type::F32], vec![Type::F32]),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    let header = b.create_block();
    let count = b.append_block_param(header, Type::I32);
    let lanes: Vec<_> = (0..width).map(|_| b.append_block_param(header, Type::F32)).collect();
    let exit = b.create_block();
    let one = b.iconst(Type::I32, 1);
    let zero = b.iconst(Type::I32, 0);
    b.jump(header, &args[..=width]);
    b.switch_to_block(header);
    let next = b.binary(BinaryOp::Isub, count, one);
    let mut updated = vec![next];
    for i in 0..width {
        let factor = b.f32const([0.75, -0.5, 0.125, -0.25][i]);
        let source = if chained && i != 0 { updated[i] } else { lanes[(i + 1) % width] };
        let product = b.binary(BinaryOp::Fmul, source, factor);
        updated.push(b.binary(BinaryOp::Fadd, lanes[i], product));
    }
    let more = b.icmp(IntCC::Sgt, next, zero);
    b.brif(more, header, &updated, exit, &[]);
    b.switch_to_block(exit);
    let mut total = updated[1];
    for &lane in &updated[2..] {
        total = b.binary(BinaryOp::Fsub, total, lane);
    }
    b.ret(&[total]);
    b.finish();
    f
}

#[cfg(feature = "loop-simd")]
#[test]
fn loop_vectors_roundtrip_bitcode_without_reordering_scalar_users() {
    let Some(mut m) = module() else { return };
    m.set_target(&m.host_triple()).unwrap();
    let vectors = m.register_vectors();
    m.enable_loop_simd();
    let cases = [("xyz", 3, false), ("xyzw", 4, false), ("chain", 3, true)];
    let functions = cases.map(|(name, width, chained)| {
        let mut f = recurrence(width, chained);
        f.name = name.to_owned();
        m.define(name, &f).unwrap();
        f
    });
    let ir = m.ir().unwrap();
    for width in [3, 4] {
        let vector = format!("<{width} x float>");
        assert_eq!(ir.contains(&format!("phi {vector}")), vectors, "{ir}");
        assert_eq!(ir.contains(&format!("fadd {vector}")), vectors, "{ir}");
    }
    assert!(!ir.contains("fadd fast"));
    let jit = roundtrip(m);
    for f in &functions {
        // SAFETY: all three exported functions take the same scalar arguments.
        let fun: extern "C" fn(i32, f32, f32, f32, f32) -> f32 =
            unsafe { std::mem::transmute(jit.address(&f.name).unwrap()) };
        for steps in [1, 2, 17, 100] {
            for x in [0.0_f32, -0.0, 0.75, -1.0, f32::MIN_POSITIVE, f32::INFINITY, f32::NAN] {
                let lanes = [x, x * 0.5, -x, -0.0];
                let mut args = vec![steps as u64];
                args.extend(lanes.map(|lane| u64::from(lane.to_bits())));
                let expected = interp::run(f, &mut interp::BufferEnv { mem: vec![] }, &args).unwrap()[0];
                let actual = fun(steps, lanes[0], lanes[1], lanes[2], lanes[3]);
                if f32::from_bits(expected as u32).is_nan() {
                    assert!(actual.is_nan());
                } else {
                    assert_eq!(actual.to_bits(), expected as u32, "{}: {steps}, {x}", f.name);
                }
            }
        }
    }
}

#[cfg(feature = "loop-simd")]
#[test]
fn loop_vectors_require_target_simd_and_respect_opt_in() {
    let Some(mut m) = module() else { return };
    let f = recurrence(3, false);
    m.enable_loop_simd();
    m.define("portable", &f).unwrap();
    if m.set_target_spec(TargetSpec {
        triple: "armv6k-none-eabihf",
        cpu: "mpcore",
        features: "+vfp2",
    }).is_ok() {
        m.define("vfp_only", &f).unwrap();
    }
    m.verify().unwrap();
    assert!(!m.ir().unwrap().contains(" x float>"));
    let Some(mut m) = module() else { return };
    m.set_target(&m.host_triple()).unwrap();
    m.define("disabled", &f).unwrap();
    assert!(!m.ir().unwrap().contains(" x float>"));
}

#[test]
fn integer_and_float_edge_cases() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("js", Signature::new(vec![Type::F64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let r = b.convert(ConvOp::ToInt32Modulo, Type::I32, x);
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
    let high = b.binary(BinaryOp::UmulHigh, a, r);
    let r = b.binary(BinaryOp::Bxor, r, high);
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
        let mut a = lumen_codegen::random::random_structured(seed);
        let mut b = lumen_codegen::random::random_graph(seed);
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
        let a = lumen_codegen::random::random_structured(seed);
        let b = lumen_codegen::random::random_graph(seed);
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
fn indirect_calls_pass_native_pointers() {
    let Some(mut m) = module() else { return };
    let sig = Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]);
    assert!(m.indirect(&sig, &[1]).is_err());
    m.indirect(&sig, &[0]).unwrap();
    assert!(m.indirect(&sig, &[0]).is_err());
    let mut f = Function::new("through", Signature::new(vec![Type::I64; 2], vec![Type::I32]));
    let callee = f.import_signature(sig);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let params = b.block_params(entry).to_vec();
    let two = b.iconst(Type::I32, 2);
    let r = b.call_indirect(callee, params[0], &[params[1], two])[0];
    b.ret(&[r]);
    b.finish();
    m.define("through", &f).unwrap();
    let ir = m.ir().unwrap();
    let call = ir.lines().find(|line| line.contains("call i32")).unwrap();
    assert!(call.contains("(ptr ") && call.contains("i32 2)") && !call.contains("i64"), "{call}");
    let jit = roundtrip(m);
    extern "C" fn scaled(at: *const u32, by: u32) -> u32 {
        // SAFETY: the caller passes one live value.
        unsafe { *at * by }
    }
    // SAFETY: matching C signatures.
    let through: extern "C" fn(u64, u64) -> u32 = unsafe { std::mem::transmute(jit.address("through").unwrap()) };
    let value = 21u32;
    assert_eq!(through(scaled as *const () as usize as u64, &raw const value as u64), 42);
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

#[test]
fn one_test_tells_whether_a_number_is_neither_zero_nor_nan() {
    let Some(mut m) = module() else { return };
    m.set_target(&m.host_triple()).unwrap();
    for (name, ty) in [("double", Type::F64), ("single", Type::F32)] {
        let mut f = Function::new(name, Signature::new(vec![ty], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.block_params(entry)[0];
        let size = b.unary(UnaryOp::Fabs, x);
        let zero = if ty == Type::F64 { b.f64const(0.0) } else { b.f32const(0.0) };
        let test = b.fcmp(FloatCC::Gt, size, zero);
        let [yes, no] = [b.create_block(), b.create_block()];
        b.brif(test, yes, &[], no, &[]);
        for (block, result) in [(yes, 7), (no, 9)] {
            b.switch_to_block(block);
            let result = b.iconst(Type::I32, result);
            b.ret(&[result]);
        }
        b.finish();
        m.define(name, &f).unwrap();
    }
    m.optimize(Optimization::Speed).unwrap();
    assert_eq!(m.ir().unwrap().contains("fabd"), cfg!(target_arch = "aarch64"));
    let jit = m.jit().unwrap();
    // SAFETY: the functions have these C signatures.
    let (double, single): (extern "C" fn(f64) -> i32, extern "C" fn(f32) -> i32) =
        unsafe { (std::mem::transmute(jit.address("double").unwrap()), std::mem::transmute(jit.address("single").unwrap())) };
    for (x, result) in [(0.0, 9), (-0.0, 9), (f64::NAN, 9), (-f64::NAN, 9), (1.0, 7), (-1.0, 7), (f64::INFINITY, 7), (f64::from_bits(1), 7)] {
        assert_eq!(double(x), result, "{x}");
    }
    for (x, result) in [(0.0, 9), (-0.0, 9), (f32::NAN, 9), (1.0, 7), (-1.0, 7), (f32::NEG_INFINITY, 7), (f32::from_bits(1), 7)] {
        assert_eq!(single(x), result, "{x}");
    }
}

#[test]
fn named_imports_follow_the_c_layout_and_check_contracts() {
    use Type::{I32, I64};
    let Some(mut m) = module() else { return };
    m.freestanding_elf();
    let sig = Signature::new(vec![I64, I32], vec![I64]);
    let abi = Import { pointers: &[(0, 4)], pointer_result: Some(8), unwind: Unwind::Never };
    for bad in [&[(1, 4)][..], &[(2, 4)], &[(0, 3)], &[(0, 1), (0, 4)]] {
        assert!(m.import(1, "find", sig.clone(), Import { pointers: bad, ..abi }).is_err());
    }
    assert!(m.import(1, "find", Signature::new(vec![I64], vec![I32]), abi).is_err());
    assert!(m.import(1, "lumen_trap", sig.clone(), abi).is_err());
    assert!(m.import(1, "bad\0name", sig.clone(), abi).is_err());
    m.import(1, "find", sig.clone(), abi).unwrap();
    assert!(m.import(1, "lookup", sig.clone(), abi).is_err());
    assert!(m.import_data(1, "find", 8).is_err());
    m.import_data(1, "storage", 8).unwrap();
    let mut f = Function::new("use_find", Signature::new(vec![I32], vec![Type::F64]));
    let callee = f.import_function(sig, 1);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let idx = b.block_params(entry)[0];
    let base = b.symbol_addr(1);
    let obj = b.call_fn(callee, &[base, idx])[0];
    let x = b.load(MemKind::F64, obj, 4);
    b.store(MemKind::F64, obj, x, -8);
    b.ret(&[x]);
    b.finish();
    assert!(m.define("storage", &f).is_err());
    m.define("use_find", &f).unwrap();
    let ir = m.ir().unwrap();
    for pattern in ["@storage = external global i8, align 8", "call ptr @find(ptr @storage, i32",
                    "declare ptr @find(ptr", "section \".text.use_find\"", "nounwind"] {
        assert!(ir.contains(pattern), "{pattern}\n{ir}");
    }
    assert!(ir.lines().any(|l| l.contains("load double") && l.contains("align 4")));
    assert!(ir.lines().any(|l| l.contains("store double") && l.contains("align 8")));
    assert!(!ir.contains("lumen_symbol_") && !ir.contains("lumen_import_"));
}

#[test]
fn alignment_survives_constant_offsets_only() {
    let Some(mut m) = module() else { return };
    let mut f = Function::new("fields", Signature::new(vec![Type::I64; 2], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry)[0];
    let offset = b.block_params(entry)[1];
    let four = b.iconst(Type::I64, 4);
    let known = b.binary(BinaryOp::Iadd, p, four);
    let unknown = b.binary(BinaryOp::Iadd, p, offset);
    let x = b.load(MemKind::F64, known, 0);
    b.store(MemKind::F64, unknown, x, 8);
    b.ret(&[]);
    b.finish();
    assert!(m.define_aligned("bad", &f, &[(0, 0)], 0).is_err());
    m.define_aligned("fields", &f, &[(0, 8)], 0).unwrap();
    let ir = m.ir().unwrap();
    assert!(ir.lines().any(|l| l.contains("load double") && l.contains("align 4")));
    assert!(ir.lines().any(|l| l.contains("store double") && l.contains("align 1")));
}

#[test]
fn unknown_imports_keep_their_unwind_edges() {
    for unwind in [Unwind::May, Unwind::Never] {
        let Some(mut m) = module() else { return };
        m.freestanding_elf();
        let sig = Signature::new(vec![], vec![]);
        let mut f = Function::new("caller", sig.clone());
        let target = f.import_function(sig.clone(), 42);
        m.import(42, "callback", sig, Import { unwind, ..Default::default() }).unwrap();
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        b.call_fn(target, &[]);
        b.ret(&[]);
        b.finish();
        m.define("caller", &f).unwrap();
        m.optimize(Optimization::Size).unwrap();
        let ir = m.ir().unwrap();
        let header = ir.split("define ").next().unwrap();
        assert_eq!(header.contains("nounwind"), unwind == Unwind::Never, "{ir}");
        if unwind == Unwind::May {
            assert!(!ir.contains("nounwind"), "{ir}");
        }
    }
}

#[test]
fn literal_range_preserves_embedded_zero_and_known_length() {
    let Some(mut m) = module() else { return };
    assert_eq!(m.byte_literal(8, b"A\0B").unwrap(), 3);
    assert_eq!(m.byte_literal(9, b"").unwrap(), 0);
    let mut f = Function::new("third", Signature::new(vec![], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    let ptr = b.symbol_addr(8);
    let value = b.load(MemKind::I32U8, ptr, 2);
    b.ret(&[value]);
    b.finish();
    m.define("third", &f).unwrap();
    let jit = roundtrip(m);
    // SAFETY: this no-argument entry returns an i32 and reads private storage.
    let third: extern "C" fn() -> u32 = unsafe { std::mem::transmute(jit.address("third").unwrap()) };
    assert_eq!(third(), b'B' as u32);
}

#[test]
fn linked_lazy_exports_share_one_guard_per_identity() {
    fn build(mut m: Module, export: &str, identity: &str) -> Module {
        let mut f = Function::new("init", Signature::new(vec![Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let status = b.iconst(Type::I32, 99);
        b.ret(&[status]);
        b.finish();
        m.define_with_pointer_params("init", &f, &[0]).unwrap();

        let mut f = Function::new("entry", Signature::new(vec![Type::F64], vec![Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.block_params(entry)[0];
        b.ret(&[x]);
        b.finish();
        m.define("entry", &f).unwrap();
        assert!(m.guard_numeric("entry", 0, "init", identity, false).is_err());
        m.guard_numeric("entry", 1, "init", identity, false).unwrap();
        m.name_export("entry", export).unwrap();
        assert_eq!(m.functions(), [export]);
        m
    }
    let Some(m) = module() else { return };
    let mut m = build(m, "counter_add", "1_2");
    m.link_export(build(module().unwrap(), "counter_get", "1_2")).unwrap();
    m.link_export(build(module().unwrap(), "other_add", "2_2")).unwrap();
    m.seal_state();
    m.verify().unwrap();
    let ir = m.ir().unwrap();
    assert_eq!(ir.matches("@lumen_state_guard_1_2 = internal").count(), 1);
    assert_eq!(ir.matches("@lumen_state_guard_2_2 = internal").count(), 1);
    assert_eq!(ir.matches("call i32 @lumen_v1_initialize(").count(), 3);
    assert_eq!(m.imports(), ["lumen_v1_initialize"]);
    assert_eq!(m.functions().len(), 3);
}

/// Exports `f0(x)` to `f5(x)`, which add the number `x` is as an int32 to a variable they share, through a local
/// that is not inlined, and return their number more than it then holds.
fn sharing(triple: Option<&str>) -> Option<Module> {
    let mut m = module()?;
    if let Some(triple) = triple {
        if let Err(why) = m.set_target(triple) {
            eprintln!("LLVM without {triple}: {why}");
            return None;
        }
    }
    let sig = Signature::new(vec![Type::F64], vec![Type::F64]);
    m.numeric_binding(1, 0, 900, 1.0).unwrap();
    let mut f = Function::new("bump", sig.clone());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let at = b.symbol_addr(900);
    let old = b.load(MemKind::F64, at, 0);
    let new = b.binary(BinaryOp::Fadd, old, x);
    b.store(MemKind::F64, at, new, 0);
    // Enough that no part gets a copy.
    for _ in 0..20 {
        let same = b.load(MemKind::F64, at, 0);
        b.store(MemKind::F64, at, same, 0);
    }
    b.ret(&[new]);
    b.finish();
    m.define_local(1, &f, &[], &[], 0, true).unwrap();
    let mut f = Function::new("whole", sig.clone());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let n = b.convert(ConvOp::ToInt32Modulo, Type::I32, x);
    let y = b.convert(ConvOp::FromSint, Type::F64, n);
    b.ret(&[y]);
    b.finish();
    m.define_local(2, &f, &[], &[], 0, false).unwrap();
    for k in 0..6 {
        let name = format!("f{k}");
        let mut f = Function::new(&*name, sig.clone());
        let (bump, whole) = (f.import_function(sig.clone(), 1), f.import_function(sig.clone(), 2));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.block_params(entry)[0];
        let y = b.call_fn(whole, &[x])[0];
        b.call_fn(bump, &[y]);
        let at = b.symbol_addr(900);
        let sum = b.load(MemKind::F64, at, 0);
        let more = b.f64const(f64::from(k));
        let out = b.binary(BinaryOp::Fadd, sum, more);
        b.ret(&[out]);
        b.finish();
        m.define(&name, &f).unwrap();
    }
    m.seal_state();
    Some(m)
}

const EXPORTS: [&str; 6] = ["f0", "f1", "f2", "f3", "f4", "f5"];

#[test]
fn eager_bitcode_reader_finishes_with_an_unterminated_slice() {
    let Some(m) = sharing(None) else { return };
    let mut bytes = m.bitcode().unwrap();
    drop(m);
    let len = bytes.len();
    bytes.push(0xff);
    let restored = Module::from_bitcode(&bytes[..len]).unwrap();
    bytes.fill(0);
    drop(bytes);
    restored.verify().unwrap();
    assert_eq!(restored.functions(), EXPORTS);
}

#[cfg(feature = "parallel-macho")]
#[test]
fn macho_linker_gets_ordered_objects_and_can_decline() {
    let module = || sharing(Some("aarch64-apple-macosx"));
    let Some(m) = module() else { return };
    let level = Optimization::Speed;
    let whole = m.compile_with_linker(level, None, |_| panic!("small module")).unwrap();
    let fallback = module().unwrap().compile_by(8, level, Some(1)).unwrap();
    for mode in 0..3 {
        let mut called = false;
        let linked = module().unwrap().compile_parts(8, level, Some(3), Some(Box::new(|objects| {
            called = true;
            assert!(objects.len() > 1);
            assert!(objects.iter().all(|o| o.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])));
            match mode {
                0 => Ok(whole.clone()),
                1 => Err("host linker unavailable".into()),
                _ => Ok(objects[0].clone()), // Missing exports or unlocalized names.
            }
        }))).unwrap();
        assert!(called);
        assert_eq!(&linked, if mode == 0 { &whole } else { &fallback });
    }
}

#[test]
fn no_optimization_leaves_the_original_module_intact() {
    let Some(m) = sharing(None) else { return };
    let before = m.ir().unwrap();
    let m = m.optimize_by(8, Optimization::None, Some(3)).unwrap();
    assert_eq!(m.ir().unwrap(), before);
}

#[test]
fn parts_linked_into_one_module_share_state_and_keep_locals_private() {
    let Some(m) = sharing(None) else { return };
    let m = m.optimize_by(8, Optimization::Speed, Some(3)).unwrap();
    let mut names = m.functions();
    names.sort();
    assert_eq!(names, EXPORTS);
    assert!(m.imports().is_empty(), "{:?}", m.imports());
    let ir = m.ir().unwrap();
    assert_eq!(ir.matches("@lumen_state_1_0 = internal").count(), 1, "{ir}");
    let bump: Vec<&str> = ir.lines().filter(|l| l.starts_with("define ") && l.contains("@lumen_local_1(")).collect();
    assert!(bump.len() == 1 && bump[0].starts_with("define internal "), "{bump:?}");
    assert!(!ir.contains("hidden") && !ir.contains("available_externally") && !ir.contains("@lumen_to_int32"), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: every export takes and returns one double.
    let call = |name: &str, x: f64| unsafe {
        std::mem::transmute::<usize, extern "C" fn(f64) -> f64>(jit.address(name).unwrap())(x)
    };
    assert_eq!(call("f0", 2.5), 3.0);
    assert_eq!(call("f1", 4294967300.0), 8.0);
    assert_eq!(call("f5", -7.0), 5.0);
}

#[test]
fn a_joined_object_defines_only_the_exports_and_does_not_depend_on_threads() {
    use object::{Object, ObjectSection, ObjectSymbol, RelocationTarget};
    for triple in ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-macosx"] {
        let compile = |threads| Some(sharing(Some(triple))?.compile_by(8, Optimization::Speed, Some(threads)).unwrap());
        let Some(bytes) = compile(1) else { continue };
        assert!(Some(&bytes) == compile(4).as_ref(), "{triple}");
        if triple.contains("apple") {
            assert_eq!(bytes[..4], [0xcf, 0xfa, 0xed, 0xfe]);
            continue;
        }
        let file = object::File::parse(&bytes[..]).unwrap();
        let of = |defined: bool| {
            let mut names: Vec<&str> = file.symbols().filter(|s| s.is_global() && s.is_undefined() != defined)
                .map(|s| s.name().unwrap())
                // Constants, which the linker folds, and what asks for the support of floats.
                .filter(|n| !n.is_empty() && !n.starts_with("__real@") && !n.starts_with("__xmm@") && *n != "_fltused").collect();
            names.sort();
            names
        };
        assert_eq!(of(true), EXPORTS, "{triple}");
        assert!(of(false).is_empty(), "{triple}: {:?}", of(false));
        assert!(file.sections().filter(|s| s.name() == Ok(".text")).count() > 1, "{triple}");
        let mut state = file.symbols().filter(|s| s.name() == Ok("lumen_state_1_0"));
        let state = (state.next().unwrap(), state.next());
        assert!(state.0.is_local() && state.1.is_none(), "{triple}");
        let mut uses = 0;
        for section in file.sections() {
            for (offset, relocation) in section.relocations() {
                assert!(offset < section.size());
                let RelocationTarget::Symbol(symbol) = relocation.target() else { panic!("{triple}: {relocation:?}") };
                uses += usize::from(file.symbol_by_index(symbol).unwrap().name() == Ok("lumen_local_1"));
            }
        }
        assert!(uses >= EXPORTS.len() - 1, "{triple}: {uses}");
    }
}

#[test]
fn a_small_module_is_not_divided() {
    let Some(host) = module().map(|m| m.host_triple()) else { return };
    let m = sharing(Some(&host)).unwrap();
    let whole = {
        let mut m = sharing(Some(&host)).unwrap();
        m.optimize(Optimization::Speed).unwrap();
        m.object().unwrap()
    };
    assert!(m.compile(Optimization::Speed, None).unwrap() == whole);
}

#[test]
fn a_local_with_pointers_is_called_before_its_body_exists() {
    let Some(mut m) = module() else { return };
    let sig = Signature::new(vec![Type::I64], vec![Type::I32]);
    m.expect_local(9, &sig, &[0]).unwrap();
    m.expect_local(9, &sig, &[0]).unwrap();
    assert!(m.expect_local(9, &sig, &[]).is_err());
    let mut f = Function::new("through", sig.clone());
    let callee = f.import_function(sig.clone(), 9);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let at = b.block_params(entry)[0];
    let r = b.call_fn(callee, &[at])[0];
    b.ret(&[r]);
    b.finish();
    m.define("through", &f).unwrap();
    let mut f = Function::new("local", sig.clone());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let at = b.block_params(entry)[0];
    let r = b.load(MemKind::I32, at, 0);
    b.ret(&[r]);
    b.finish();
    m.define_local_owned(9, f, &[0], &[], 0, true).unwrap();
    m.expect_local(9, &sig, &[0]).unwrap();
    m.verify().unwrap();
    let jit = roundtrip(m);
    // SAFETY: matching C signatures.
    let through: extern "C" fn(u64) -> u32 = unsafe { std::mem::transmute(jit.address("through").unwrap()) };
    let value = 21u32;
    assert_eq!(through(&raw const value as u64), 21);
}

#[test]
fn callback_addresses_preserve_the_locals_c_signature() {
    let Some(mut m) = module() else { return };
    let sig = Signature::new(vec![Type::I64], vec![Type::I32]);
    let mut f = Function::new("local", sig.clone());
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    let result = b.iconst(Type::I32, 7);
    b.ret(&[result]);
    b.finish();
    assert!(m.callback(4, 3, &sig, &[0]).is_err());
    m.define_local(3, &f, &[0], &[], 0, true).unwrap();
    assert!(m.callback(4, 3, &sig, &[]).is_err());
    m.callback(4, 3, &sig, &[0]).unwrap();
    assert!(m.callback(4, 3, &sig, &[0]).is_err());
    assert!(m.import_data(4, "cannot_replace_callback", 1).is_err());
    let mut outer = Function::new("take_address", Signature::new(vec![], vec![Type::I64]));
    let mut b = FunctionBuilder::new(&mut outer);
    b.create_entry_block();
    let addr = b.symbol_addr(4);
    b.ret(&[addr]);
    b.finish();
    m.define("take_address", &outer).unwrap();
    let ir = m.ir().unwrap();
    assert!(ir.contains("ptrtoint (ptr @lumen_local_3 to i64)"), "{ir}");
    assert!(!ir.contains("lumen_symbol_4"));
}
