//! The shared JIT front end on the toy language: speculation exits resume at the exact pc, OSR
//! enters running loops, throws from native code unwind through handlers, coroutines fall back
//! to the interpreter where they must.

mod support;

use std::cell::Cell;
use std::rc::Rc;

use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;
use lumen_vm::exec::{tier, Resume, Suspend};
use support::toy::*;

fn toy(mode: JitMode) -> Toy {
    Toy {
        jit: ToyJit(mode),
        ..Toy::default()
    }
}

fn s(x: &str) -> Value {
    Value::str(x)
}

fn proto_of(f: &Value) -> Rc<Proto<Toy>> {
    match f {
        Value::Func(c) => c.proto.clone(),
        _ => panic!("not a function"),
    }
}

fn field(t: &Value, k: &str) -> Value {
    match t {
        Value::Table(t) => t.borrow().map.get(k).cloned().unwrap_or_default(),
        _ => panic!("not a table"),
    }
}

fn table(items: &[Value]) -> Value {
    let t = Value::table();
    if let Value::Table(r) = &t {
        r.borrow_mut().arr = items.to_vec();
    }
    t
}

/// `f(t): t.n = t.n + 1; return t[0] + t[1]`. The add's operands come out of a table, so the
/// native code guards them to be numbers; strings take the toy's slow path (concatenation).
fn guarded_add() -> Value {
    let mut b = Builder::<Toy>::new("guarded_add", 1, false);
    let (n, one) = (b.konst(s("n")), b.konst(num(1.0)));
    b.keyed(Op::GetField, 1, 0, n);
    b.abc(Op::AddK, 1, 1, one as u8);
    b.keyed(Op::SetField, 1, 0, n);
    b.load_int(2, 0).unwrap();
    b.abc(Op::GetIndex, 2, 0, 2);
    b.load_int(3, 1).unwrap();
    b.abc(Op::GetIndex, 3, 0, 3);
    b.abc(Op::Add, 4, 2, 3);
    b.abc(Op::Return, 4, 2, 0);
    func(build(b))
}

fn arithmetic_method(ops: usize, call: bool) -> Value {
    let mut b = Builder::<Toy>::new("compute", 1, false);
    let one = b.konst(num(1.0));
    for _ in 0..ops {
        b.abc(Op::AddK, 0, 0, one as u8);
    }
    if call {
        let count = b.konst(Value::Native(n_count));
        b.load_k(1, count);
        b.abc(Op::Call, 1, 1, 1);
    }
    b.abc(Op::Return, 0, 2, 0);
    func(build(b))
}

#[test]
fn traces_promote_a_frequently_called_arithmetic_method_and_guard_its_parameters() {
    let mut vm = toy(JitMode::Traces);
    let f = arithmetic_method(12, false);
    let p = proto_of(&f);
    let twice = caller_of(f);
    for _ in 0..=tier::CALL_MASK {
        assert_eq!(run_fn(&mut vm, twice.clone(), &[num(30.0)]), Ok(vec![num(42.0), num(42.0)]));
    }
    assert_eq!(p.jit.compiles(), 0, "the first entry sample is too early");
    for _ in 0..8192 {
        assert_eq!(run_fn(&mut vm, twice.clone(), &[num(30.0)]), Ok(vec![num(42.0), num(42.0)]));
    }
    assert_eq!(p.tier.fstate.get(), tier::FS_CODE);
    assert_eq!(p.jit.compiles(), 1);
    assert!(!proto_of(&twice).jit.has_code());
    assert!(matches!(run_fn(&mut vm, twice.clone(), &[s("x")]), Err(Value::Str(m)) if m.contains("arithmetic")));
    assert_eq!(run_fn(&mut vm, twice, &[num(1.0)]), Ok(vec![num(13.0), num(13.0)]));
}

#[test]
fn hot_method_respects_breakpoints_mode_switches_and_recompile_limit() {
    let mut vm = toy(JitMode::LeafLoops);
    let f = arithmetic_method(12, false);
    let p = proto_of(&f);
    let twice = caller_of(f);
    let check = |vm: &mut Toy| {
        assert_eq!(run_fn(vm, twice.clone(), &[num(30.0)]), Ok(vec![num(42.0), num(42.0)]));
    };
    // Arrange for the next invocation to sample the call counter. Skip the
    // warmup here because the promotion test already covers that path.
    p.tier.calls.set(1 << 16);
    let next_sample = || p.tier.calls.set(p.tier.calls.get() | tier::CALL_MASK);
    next_sample();
    check(&mut vm);
    assert!(!p.jit.has_code());
    vm.jit = ToyJit(JitMode::Traces);
    next_sample();
    check(&mut vm);
    assert!(p.jit.has_code());
    vm.jit = ToyJit(JitMode::Off);
    for _ in 0..tier::MAX_ENTRY_FAILS {
        assert!(run_fn(&mut vm, twice.clone(), &[s("x")]).is_err());
    }
    assert!(p.jit.has_code(), "disabled code never ran its entry guards");
    vm.jit = ToyJit(JitMode::Traces);
    for _ in 0..tier::MAX_ENTRY_FAILS {
        assert!(run_fn(&mut vm, twice.clone(), &[s("x")]).is_err());
    }
    assert!(!p.jit.has_code());
    check(&mut vm);
    assert_eq!(p.jit.compiles(), 2);
    assert!(debug::set_breakpoint(&p, 0));
    check(&mut vm);
    assert!(!p.jit.has_code());
    assert!(debug::clear_breakpoint(&p, 0));
    next_sample();
    check(&mut vm);
    assert!(p.jit.has_code());
    assert_eq!(p.jit.compiles(), tier::MAX_COMPILES);
    assert!(debug::set_breakpoint(&p, 0));
    assert!(debug::clear_breakpoint(&p, 0));
    next_sample();
    check(&mut vm);
    assert!(!p.jit.has_code());
    assert_eq!(p.jit.compiles(), tier::MAX_COMPILES);
}

#[test]
fn traces_leave_conditional_cycles_to_the_loop_policy() {
    let mut vm = toy(JitMode::Traces);
    let mut b = Builder::<Toy>::new("conditional_cycle", 1, false);
    let one = b.konst(num(1.0));
    for _ in 0..12 {
        b.abc(Op::AddK, 0, 0, one as u8);
    }
    let repeat = b.jump(Op::JumpIfNot, 0);
    b.patch(repeat, 0).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    p.tier.calls.set(65_535);
    assert_eq!(run_fn(&mut vm, caller_of(f), &[num(30.0)]), Ok(vec![num(42.0), num(42.0)]));
    assert_eq!(p.jit.compiles(), 0);
}

#[test]
fn traces_compile_computation_across_a_runtime_call() {
    let mut vm = toy(JitMode::Traces);
    let f = arithmetic_method(32, true);
    let p = proto_of(&f);
    p.tier.calls.set(65_535);
    assert_eq!(run_fn(&mut vm, caller_of(f), &[num(10.0)]), Ok(vec![num(42.0), num(42.0)]));
    assert!(p.jit.has_code());
}

#[test]
fn traces_skip_accessors_short_calls_and_oversized_methods_even_when_hot() {
    let mut vm = toy(JitMode::Traces);
    for (ops, call) in [(0, false), (1, false), (12, true), (140, false)] {
        let f = arithmetic_method(ops, call);
        let p = proto_of(&f);
        p.tier.calls.set(65_535);
        let expected = num(ops as f64);
        assert_eq!(run_fn(&mut vm, caller_of(f), &[num(0.0)]), Ok(vec![expected.clone(), expected]));
        assert_eq!(p.jit.compiles(), 0);
    }
}

#[test]
fn trace_enters_only_the_loop_and_resumes_each_side_exit_once() {
    // s = count(nil); for i = 1,n do s += i; if i == 6000 then s += 100 end end
    // return sumdiff(s, 10). All three calls must run in the interpreter.
    let mut b = Builder::<Toy>::new("trace_calls", 1, false);
    let count = b.konst(Value::Native(n_count));
    let add = b.konst(Value::Native(n_sumdiff));
    b.load_k(1, count);
    b.abc(Op::LoadNil, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::Move, 2, 0, 0);
    b.load_int(3, 1).unwrap();
    b.load_int(4, 1).unwrap();
    b.load_int(5, 6000).unwrap();
    let done = b.jump(Op::ForNPrep, 2);
    let header = b.pc();
    b.abc(Op::Add, 1, 1, 4);
    let skip = b.cmp_jump(Op::JumpIfEq, 4, 5, true);
    b.load_k(6, add);
    b.abc(Op::Move, 7, 1, 0);
    b.load_int(8, 100).unwrap();
    b.abc(Op::Call, 6, 3, 2);
    b.abc(Op::Move, 1, 6, 0);
    b.here(skip).unwrap();
    b.jump_to(Op::ForNLoop, 2, None, header).unwrap();
    b.here(done).unwrap();
    b.load_k(6, add);
    b.abc(Op::Move, 7, 1, 0);
    b.load_int(8, 10).unwrap();
    b.abc(Op::Call, 6, 3, 3);
    b.abc(Op::Return, 6, 3, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    let mut vm = toy(JitMode::Traces);
    let mut interp = toy(JitMode::Off);
    let expected = run_fn(&mut interp, f.clone(), &[num(10_000.0)]).unwrap();
    assert_eq!(expected, vec![num(50_005_111.0), num(50_005_091.0)]);
    let before = p.tier.ticks.get();
    assert_eq!(run_fn(&mut vm, f.clone(), &[num(10_000.0)]), Ok(expected.clone()));
    assert!(p.jit.has_trace(header));
    assert!(p.tier.ticks.get() - before < 5000, "native iterations bypass interpreter ticks");
    // A trace must never be treated as a function entry on subsequent calls.
    assert_eq!(run_fn(&mut vm, f.clone(), &[num(0.0)]), Ok(vec![num(11.0), num(-9.0)]));
    assert_eq!(run_fn(&mut vm, f.clone(), &[num(10_000.0)]), Ok(expected.clone()));
    assert_eq!(p.jit.compiles(), 1);
    p.request_native();
    assert_eq!(run_fn(&mut vm, f, &[num(10_000.0)]), Ok(expected));
    assert!(!p.jit.has_trace(header));
    assert!(p.jit.has_code());
}

#[test]
fn traces_share_a_bounded_module_budget_and_keep_live_registers() {
    // Every loop carries the previous loop's accumulator through its side exit.
    let mut b = Builder::<Toy>::new("trace_budget", 1, false);
    b.load_int(1, 0).unwrap();
    let mut headers = Vec::new();
    for _ in 0..3 {
        b.abc(Op::Move, 2, 0, 0);
        b.load_int(3, 1).unwrap();
        b.load_int(4, 1).unwrap();
        let done = b.jump(Op::ForNPrep, 2);
        let header = b.pc();
        headers.push(header);
        b.abc(Op::Add, 1, 1, 4);
        b.jump_to(Op::ForNLoop, 2, None, header).unwrap();
        b.here(done).unwrap();
    }
    b.abc(Op::Return, 1, 2, 0);
    let mut vm = toy(JitMode::Traces);
    let f = func(build(b));
    let p = proto_of(&f);
    for _ in 0..3 {
        let before = p.tier.ticks.get();
        assert_eq!(run_fn(&mut vm, f.clone(), &[num(10_000.0)]), Ok(vec![num(150_015_000.0)]));
        assert!(p.tier.ticks.get() - before < 19_000);
        assert!(p.jit.has_trace(headers[0]));
        assert!(p.jit.has_trace(headers[1]));
        assert!(!p.jit.has_trace(headers[2]));
        assert_eq!(p.jit.compiles(), 2);
    }
}

#[test]
fn trace_keeps_a_fixed_call_and_live_accumulator_inside_a_hot_loop() {
    let mut b = Builder::<Toy>::new("trace_nested", 1, false);
    let add = b.konst(Value::Native(n_sumdiff));
    b.load_int(1, 0).unwrap();
    b.abc(Op::Move, 2, 0, 0);
    b.load_int(3, 1).unwrap();
    b.load_int(4, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 2);
    let header = b.pc();
    for _ in 0..5 {
        b.abc(Op::Add, 1, 1, 3);
    }
    b.load_k(5, add);
    b.abc(Op::Move, 6, 1, 0);
    b.abc(Op::Move, 7, 4, 0);
    b.abc(Op::Call, 5, 3, 2);
    b.abc(Op::Move, 1, 5, 0);
    for _ in 0..5 {
        b.abc(Op::Sub, 1, 1, 3);
    }
    b.jump_to(Op::ForNLoop, 2, None, header).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    let mut vm = toy(JitMode::Traces);
    assert_eq!(run_fn(&mut vm, f.clone(), &[num(10_000.0)]), Ok(vec![num(50_005_000.0)]));
    assert!(p.jit.has_trace(header));
    assert!(p.tier.ticks.get() < 5000);
    assert_eq!(run_fn(&mut vm, f, &[num(2.0)]), Ok(vec![num(3.0)]));
}

#[test]
fn trace_skips_a_loop_with_no_complete_native_iteration() {
    let mut vm = toy(JitMode::Traces);
    let calls = closure_loop();
    assert_eq!(run_fn(&mut vm, calls.clone(), &[num(10_000.0)]), Ok(vec![num(10_000.0)]));
    assert_eq!(proto_of(&calls).jit.compiles(), 0);
}

#[test]
fn native_leaves_borrow_arguments_and_recheck_the_callee_and_result_count() {
    for mode in [JitMode::Off, JitMode::Eager] {
        let mut vm = toy(mode);
        for n in [1, 2] {
            let mut b = Builder::<Toy>::new("apply", 3, false);
            b.abc(Op::Call, 0, 3, n + 1);
            b.abc(Op::Return, 0, n + 1, 0);
            let f = func(build(b));
            if mode == JitMode::Eager {
                assert!(jit::compile_now(&mut vm, &proto_of(&f)));
            }
            let invoke = |vm: &mut Toy, callee| {
                run_fn(vm, f.clone(), &[Value::Native(callee), num(8.0), num(5.0)])
            };
            let before = vm.native_leaves;
            let mut count = vec![num(2.0)];
            let mut sum = vec![num(13.0)];
            if n == 2 {
                count.push(Value::default());
                sum.push(num(3.0));
            }
            assert_eq!(invoke(&mut vm, n_count), Ok(count.clone()));
            assert_eq!(invoke(&mut vm, n_sumdiff), Ok(sum));
            assert_eq!(invoke(&mut vm, n_error), Err(num(8.0)));
            assert_eq!(invoke(&mut vm, n_count), Ok(count));
            assert_eq!(vm.native_leaves - before, if n == 1 { 2 } else { 0 });
        }
    }
}

#[test]
fn branch_feedback_is_lazy_without_read_kind_speculation() {
    // Toy has a JIT but does not request speculative number reads.
    let mut b = Builder::<Toy>::new("min", 2, false);
    let lt = b.cmp_jump(Op::JumpIfLt, 0, 1, false);
    b.abc(Op::Return, 1, 2, 0);
    b.here(lt).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    let warm = [num(5.0), num(2.0)];
    for mode in [JitMode::Off, JitMode::AotOnly] {
        assert_eq!(run_fn(&mut toy(mode), f.clone(), &warm), Ok(vec![num(2.0)]));
        assert_eq!(p.jit.feedback_table_bytes(), 0);
    }
    let mut vm = toy(JitMode::On);
    for _ in 0..15 {
        assert_eq!(run_fn(&mut vm, f.clone(), &warm), Ok(vec![num(2.0)]));
    }
    assert_eq!(p.jit.feedback_table_bytes(), std::mem::size_of_val(&*p.code));
    assert!(jit::compile_now(&mut vm, &p));
    // The never-taken branch still has its ordinary semantics in native code.
    assert_eq!(run_fn(&mut vm, f, &[num(-1.0), num(3.0)]), Ok(vec![num(-1.0)]));
}

#[test]
fn aot_only_interprets_hot_code_without_a_native_image() {
    let mut vm = toy(JitMode::AotOnly);
    let sum = sum_loop();
    let p = proto_of(&sum);
    for hint in [false, true] {
        if hint {
            p.request_native();
        }
        assert_eq!(run_fn(&mut vm, sum.clone(), &[num(10_000.0)]), Ok(vec![num(50_005_000.0)]));
        assert!(!jit::compile_now(&mut vm, &p));
        assert_eq!(p.jit.compiles(), 0);
        assert!(!p.jit.has_code());
    }
    vm.jit = ToyJit(JitMode::Eager);
    assert!(jit::compile_now(&mut vm, &p));
    vm.jit = ToyJit(JitMode::AotOnly);
    assert!(jit::compile_now(&mut vm, &p));
    assert_eq!(run_fn(&mut vm, sum, &[num(10_000.0)]), Ok(vec![num(50_005_000.0)]));
    assert_eq!(p.jit.compiles(), 1);
}

#[test]
fn leaf_loops_selects_hot_backedges_and_honours_explicit_requests() {
    let mut vm = toy(JitMode::LeafLoops);
    let args = &[num(10_000.0)];
    let sum = sum_loop();
    assert_eq!(run_fn(&mut vm, sum.clone(), args), Ok(vec![num(50_005_000.0)]));
    assert!(proto_of(&sum).jit.has_code());

    let calls = closure_loop();
    let p = proto_of(&calls);
    assert_eq!(run_fn(&mut vm, calls.clone(), args), Ok(vec![num(10_000.0)]));
    assert_eq!(p.jit.compiles(), 0);
    p.request_native();
    assert_eq!(run_fn(&mut vm, calls, args), Ok(vec![num(10_000.0)]));
    assert!(p.jit.has_code());
}

#[test]
fn leaf_loops_uses_the_language_extension_lowering() {
    // Both extensions copy i into R1, but only the checked move has an inline lowering.
    let mut vm = toy(JitMode::LeafLoops);
    for (ext, eligible) in [(EXT_CHECKED, true), (EXT_ADDI, false)] {
        let mut b = Builder::<Toy>::new("ext_loop", 1, false);
        b.load_int(1, 0).unwrap();
        b.abc(Op::Move, 2, 0, 0);
        b.load_int(3, 1).unwrap();
        b.load_int(4, 1).unwrap();
        let done = b.jump(Op::ForNPrep, 2);
        let body = b.pc();
        b.ext(ext, 1, 4, 0);
        b.jump_to(Op::ForNLoop, 2, None, body).unwrap();
        b.here(done).unwrap();
        b.abc(Op::Return, 1, 2, 0);
        let f = func(build(b));
        assert_eq!(run_fn(&mut vm, f.clone(), &[num(10_000.0)]), Ok(vec![num(10_000.0)]));
        assert_eq!(proto_of(&f).jit.has_code(), eligible);
    }
}

#[test]
fn leaf_loops_skips_hot_entries_without_poisoning_eager_compilation() {
    let mut vm = toy(JitMode::LeafLoops);
    let mut b = Builder::<Toy>::new("identity", 1, false);
    b.abc(Op::Return, 0, 2, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    for _ in 0..=tier::CALL_MASK {
        assert_eq!(run_fn(&mut vm, f.clone(), &[num(3.0)]), Ok(vec![num(3.0)]));
    }
    assert_eq!(p.jit.compiles(), 0);
    vm.jit = ToyJit(JitMode::Eager);
    assert_eq!(run_fn(&mut vm, f, &[num(3.0)]), Ok(vec![num(3.0)]));
    assert!(p.jit.has_code());
}

#[test]
fn trivial_boxed_constants_still_release_the_previous_destination() {
    let mut vm = toy(JitMode::Eager);
    let mut b = Builder::<Toy>::new("constant", 1, false);
    let k = b.konst(Value::Bool(true));
    b.load_k(0, k);
    b.abc(Op::Return, 0, 2, 0);
    let f = func(build(b));
    let old = table(&[]);
    let Value::Table(t) = &old else { unreachable!() };
    let count = Rc::strong_count(t);
    assert_eq!(run_fn(&mut vm, f.clone(), std::slice::from_ref(&old)), Ok(vec![Value::Bool(true)]));
    assert!(proto_of(&f).jit.has_code());
    assert_eq!(Rc::strong_count(t), count);
}

fn install_toy_image(vm: &mut Toy, f: &Value, twin: &Value) -> bool {
    use jit::aot;
    use lumen_common::aot::Language;

    let version = [1; 16];
    if aot::host_target(version, 1).is_none() {
        return false;
    }
    let p = proto_of(f);
    let protos = std::slice::from_ref(&p);
    // Only the container needs a language ID. No frontend bytecode is embedded.
    let (image, skipped) = aot::encode(vm, Language::JavaScript, version, 1, &[], protos, &[proto_of(twin)]).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    let image = image.unwrap();
    let (_, _, metadata) = aot::parts(&image).unwrap();
    // A native image may come from an executable with the same bytecode
    // format but different host features. Its second u64 identifies the VM
    // layout. Reject it before installing even the first function.
    let mut incompatible = metadata.to_vec();
    incompatible[8] ^= 1;
    let err = aot::load(vm, protos, &image, &incompatible, version, 1).unwrap_err();
    assert!(err.contains("VM layout"), "{err}");
    assert!(!p.jit.has_code());
    assert_eq!(aot::load(vm, protos, &image, metadata, version, 1).unwrap(), 1);
    assert!(p.jit.has_code());
    true
}

#[test]
fn image_returns_polymorphic_arithmetic_without_losing_native_code() {
    let build_add = || {
        let mut b = Builder::<Toy>::new("add", 2, false);
        b.abc(Op::Add, 0, 0, 1);
        b.abc(Op::Return, 0, 2, 0);
        func(build(b))
    };
    let mut vm = toy(JitMode::AotOnly);
    let f = build_add();
    let p = proto_of(&f);
    if !install_toy_image(&mut vm, &f, &build_add()) {
        return;
    }
    let compiles = p.jit.compiles();
    for _ in 0..tier::DEOPT_LIMIT * 2 {
        assert_eq!(run_fn(&mut vm, f.clone(), &[s("a"), s("b")]), Ok(vec![s("ab")]));
        assert_eq!(run_fn(&mut vm, f.clone(), &[num(11.0), num(12.0)]), Ok(vec![num(23.0)]));
        assert!(run_fn(&mut vm, f.clone(), &[s("a"), num(2.0)]).is_err());
    }
    assert!(p.jit.has_code());
    assert_eq!(p.jit.compiles(), compiles);
}

#[test]
fn literal_string_additions_do_not_retire_native_code() {
    // Predict both operand orders, a copied literal and the result of an
    // earlier addition. The last operand is a boxed parameter, not a literal.
    for reverse in [false, true] {
        let mut b = Builder::<Toy>::new("concat", 1, false);
        let prefix = b.konst(s("a"));
        b.load_k(1, prefix);
        b.abc(Op::Move, 2, 1, 0);
        b.load_int(1, 0).unwrap();
        let (x, y) = if reverse { (0, 2) } else { (2, 0) };
        b.abc(Op::Add, 2, x, y);
        b.abc(Op::Add, 0, 2, 0);
        b.abc(Op::Return, 0, 2, 0);
        let f = func(build(b));
        let p = proto_of(&f);
        let mut vm = toy(JitMode::Eager);
        for _ in 0..tier::DEOPT_LIMIT * 2 {
            let want = if reverse { "bab" } else { "abb" };
            assert_eq!(run_fn(&mut vm, f.clone(), &[s("b")]), Ok(vec![s(want)]));
        }
        assert!(p.jit.has_code());
        assert_eq!(p.jit.compiles(), 1);
        assert!(run_fn(&mut vm, f, &[num(1.0)]).is_err());
    }
}

#[test]
fn arithmetic_after_a_mixed_join_keeps_both_paths_native() {
    // At the join there is a literal string on one edge and a number on
    // the other. The same additions must support both, even after warmup.
    let mut b = Builder::<Toy>::new("mixed", 1, false);
    let text = b.konst(s("a"));
    let number = b.konst(num(2.0));
    b.load_k(1, text);
    let skip = b.jump(Op::JumpIfNot, 0);
    b.load_k(1, number);
    b.here(skip).unwrap();
    b.abc(Op::Add, 1, 1, 1);
    b.abc(Op::Add, 1, 1, 1);
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    let p = proto_of(&f);
    let mut vm = toy(JitMode::Eager);
    for _ in 0..tier::DEOPT_LIMIT * 2 {
        assert_eq!(run_fn(&mut vm, f.clone(), &[Value::Bool(true)]), Ok(vec![num(8.0)]));
        assert_eq!(run_fn(&mut vm, f.clone(), &[Value::Bool(false)]), Ok(vec![s("aaaa")]));
    }
    assert!(p.jit.has_code());
    assert_eq!(p.jit.compiles(), 1);
}

#[test]
fn guard_failure_resumes_at_the_exact_pc() {
    let mut toy = toy(JitMode::Eager);
    let f = guarded_add();
    let t = table(&[num(2.0), num(3.0)]);
    t_set_n(&t, 0.0);
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&t)), Ok(vec![num(5.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    // The guard on the add fails: the interpreter runs the add (and only the add) again.
    let u = table(&[s("a"), s("b")]);
    t_set_n(&u, 0.0);
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
    assert_eq!(field(&u, "n"), num(1.0), "the ops before the guard ran once");
    assert!(p.jit.has_code(), "one failure keeps the code");
    // Failing again and again widens the add to the generic path in a recompile.
    for i in 0..tier::DEOPT_LIMIT + 1 {
        assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
        assert_eq!(field(&u, "n"), num(i as f64 + 2.0));
    }
    assert_eq!(p.jit.compiles(), 2);
    assert!(p.jit.has_code());
    assert_eq!(run_fn(&mut toy, f.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab")]));
    assert_eq!(run_fn(&mut toy, f, std::slice::from_ref(&t)), Ok(vec![num(5.0)]));
}

fn t_set_n(t: &Value, n: f64) {
    if let Value::Table(r) = t {
        r.borrow_mut().map.insert("n".into(), num(n));
    }
}

/// An entry guard: the parameter was a number when the code was compiled.
#[test]
fn entry_guards_fall_back_and_recompile() {
    let mut toy = toy(JitMode::Eager);
    let mut b = Builder::<Toy>::new("inc", 1, false);
    let one = b.konst(num(1.0));
    b.abc(Op::AddK, 1, 0, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(1.0)]), Ok(vec![num(2.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    for _ in 0..tier::MAX_ENTRY_FAILS {
        let e = run_fn(&mut toy, f.clone(), &[s("x")]).unwrap_err();
        assert!(matches!(e, Value::Str(m) if m.contains("arithmetic")));
    }
    // Recompiled with the parameter boxed.
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(41.0)]), Ok(vec![num(42.0)]));
    assert!(p.jit.has_code() && p.jit.compiles() == 2);
}

/// `sum(n): s = 0; for i = 1, n do s = s + i end; return s`, called once: the loop is compiled
/// at a tick boundary of its backedge counter and entered there, in the middle of the loop.
#[test]
fn osr_enters_a_running_loop() {
    let mut toy = toy(JitMode::On);
    let f = sum_loop();
    let n = 10_000.0;
    assert_eq!(run_fn(&mut toy, f.clone(), &[num(n)]), Ok(vec![num(n * (n + 1.0) / 2.0)]));
    let p = proto_of(&f);
    assert!(p.jit.has_code());
    assert_eq!(p.tier.calls.get(), 1, "entered once, by the interpreter");
    assert!(p.tier.ticks.get() as usize >= tier::TICK_MASK as usize);

    // A while loop (compare-and-jump, `JumpBack`) whose accumulator is a string until the
    // loop's middle: the compile then sees a number, and so do later entries.
    let mut b = Builder::<Toy>::new("while", 1, false);
    let one = b.konst(num(1.0));
    b.load_int(1, 0).unwrap();
    b.load_int(2, 1).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGt, 2, 0, false);
    b.abc(Op::Add, 1, 1, 2);
    b.abc(Op::AddK, 2, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let w = func(build(b));
    let mut off = self::toy(JitMode::Off);
    for n in [3_000.0, 5_000.0] {
        let want = run_fn(&mut off, w.clone(), &[num(n)]);
        assert_eq!(run_fn(&mut toy, w.clone(), &[num(n)]), want);
    }
    assert!(proto_of(&w).jit.has_code());
}

/// A loop over a table whose items turn into strings halfway: the native loop exits at the
/// add, the interpreter takes the slow path, and the next backedge enters the code again.
#[test]
fn osr_reenters_after_an_exit() {
    check_osr_guard_exit(JitMode::On);
}

#[test]
fn trace_reenters_after_a_failing_numeric_guard() {
    check_osr_guard_exit(JitMode::Traces);
}

fn check_osr_guard_exit(mode: JitMode) {
    let mut b = Builder::<Toy>::new("tsum", 2, false);
    b.load_int(2, 0).unwrap();
    b.abc(Op::Move, 3, 1, 0);
    b.load_int(4, 1).unwrap();
    b.load_int(5, 0).unwrap();
    let exit = b.jump(Op::ForNPrep, 3);
    let body = b.pc();
    b.abc(Op::GetIndex, 6, 0, 5);
    b.abc(Op::Add, 2, 2, 6);
    b.jump_to(Op::ForNLoop, 3, None, body).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 2, 2, 0);
    let f = func(build(b));
    let mut items: Vec<Value> = (0..3000).map(|i| num(i as f64)).collect();
    items[2000] = s("x");
    let t = table(&items);
    let mut on = toy(mode);
    let mut off = toy(JitMode::Off);
    let want = run_fn(&mut off, f.clone(), &[t.clone(), num(2999.0)]);
    assert!(matches!(&want, Err(Value::Str(m)) if m.contains("arithmetic")));
    assert_eq!(run_fn(&mut on, f.clone(), &[t.clone(), num(2999.0)]), want);
    assert_eq!(run_fn(&mut on, f.clone(), &[t, num(1999.0)]), Ok(vec![num(1999.0 * 2000.0 / 2.0)]));
    assert!(proto_of(&f).jit.has_code());
    assert_eq!(proto_of(&f).jit.has_trace(body), mode == JitMode::Traces);
}

/// `f(n, k): try for i = 1, n do s = s + i; if i == k then error(s) end end return s
/// catch e return "caught", e end`.
fn throwing_loop() -> Value {
    let mut b = Builder::<Toy>::new("throwing_loop", 2, false);
    let (err, caught) = (b.konst(native(n_error)), b.konst(s("caught")));
    let catch = b.jump(Op::PushHandler, 2);
    b.load_int(3, 0).unwrap();
    b.abc(Op::Move, 4, 0, 0);
    b.load_int(5, 1).unwrap();
    b.load_int(6, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 4);
    let body = b.pc();
    b.abc(Op::Add, 3, 3, 6);
    let skip = b.cmp_jump(Op::JumpIfEq, 6, 1, true);
    b.load_k(7, err);
    b.abc(Op::Move, 8, 3, 0);
    b.abc(Op::Call, 7, 2, 1);
    b.here(skip).unwrap();
    b.jump_to(Op::ForNLoop, 4, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::PopHandler, 0, 0, 0);
    b.abc(Op::Return, 3, 2, 0);
    b.here(catch).unwrap();
    b.load_k(3, caught);
    b.abc(Op::Move, 4, 2, 0);
    b.abc(Op::Return, 3, 3, 0);
    func(build(b))
}

fn native(f: NativeFn) -> Value {
    Value::Native(f)
}

#[test]
fn nested_handlers_only_replace_the_exception_slot_on_throw() {
    fn nested() -> Value {
        let mut b = Builder::<Toy>::new("nested", 2, false);
        let err = b.konst(native(n_error));
        b.load_int(2, 31).unwrap();
        b.load_int(3, 47).unwrap();
        let outer = b.jump(Op::PushHandler, 2);
        let inner = b.jump(Op::PushHandler, 3);
        // Both slots still hold their original numbers on normal edges.
        let normal = b.jump(Op::JumpIfNot, 0);
        let keep = b.jump(Op::JumpIfNot, 1);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.here(keep).unwrap();
        b.load_k(4, err);
        b.load_int(5, 83).unwrap();
        b.abc(Op::Call, 4, 2, 1);
        b.here(normal).unwrap();
        b.abc(Op::PopHandler, 0, 0, 0);
        b.here(inner).unwrap();
        b.abc(Op::PopHandler, 0, 0, 0);
        b.here(outer).unwrap();
        b.abc(Op::Return, 2, 3, 0);
        func(build(b))
    }
    for mode in [JitMode::Off, JitMode::On, JitMode::Eager, JitMode::AotOnly] {
        let mut vm = toy(mode);
        let f = nested();
        let p = proto_of(&f);
        match mode {
            JitMode::AotOnly if !install_toy_image(&mut vm, &f, &nested()) => continue,
            JitMode::On | JitMode::Eager => assert!(jit::compile_now(&mut vm, &p)),
            _ => {}
        }
        for _ in 0..tier::DEOPT_LIMIT * 2 {
            for (throw, pop, a, b) in [(false, false, 31.0, 47.0), (true, false, 31.0, 83.0), (true, true, 83.0, 47.0)] {
                let args = [Value::Bool(throw), Value::Bool(pop)];
                assert_eq!(run_fn(&mut vm, f.clone(), &args), Ok(vec![num(a), num(b)]), "{mode:?}, {args:?}");
            }
        }
        assert_eq!(p.jit.has_code(), mode != JitMode::Off);
    }
}

#[test]
fn throws_from_native_code_unwind_through_handlers() {
    let f = throwing_loop();
    for mode in [JitMode::Eager, JitMode::On] {
        let mut t = toy(mode);
        let mut off = toy(JitMode::Off);
        for (n, k) in [(10.0, 4.0), (5000.0, 3000.0), (5000.0, -1.0)] {
            let want = run_fn(&mut off, f.clone(), &[num(n), num(k)]);
            assert_eq!(run_fn(&mut t, f.clone(), &[num(n), num(k)]), want, "{mode:?} {n} {k}");
        }
        assert_eq!(t.trace, off.trace, "{mode:?}: throw sites");
    }
    assert!(proto_of(&f).jit.has_code());

    // A callee's native code throws (arithmetic on a string) two frames below a handler.
    let mut h = Builder::<Toy>::new("h", 1, false);
    let one = h.konst(num(1.0));
    h.line(7);
    h.abc(Op::SubK, 1, 0, one as u8);
    h.abc(Op::Return, 1, 2, 0);
    let h = func(build(h));
    let mut mid = Builder::<Toy>::new("mid", 1, false);
    let hk = mid.konst(h);
    mid.line(3);
    mid.load_k(1, hk);
    mid.abc(Op::Move, 2, 0, 0);
    mid.line(4);
    mid.abc(Op::Call, 1, 2, 2);
    mid.abc(Op::Return, 1, 2, 0);
    let mid = func(build(mid));
    let mut p = Builder::<Toy>::new("protect", 1, false);
    let mk = p.konst(mid);
    let catch = p.jump(Op::PushHandler, 1);
    p.load_k(2, mk);
    p.abc(Op::Move, 3, 0, 0);
    p.abc(Op::Call, 2, 2, 2);
    p.abc(Op::PopHandler, 0, 0, 0);
    p.abc(Op::Return, 2, 2, 0);
    p.here(catch).unwrap();
    p.abc(Op::Return, 1, 2, 0);
    let protect = func(build(p));
    let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
    for arg in [num(5.0), s("x"), num(6.0), s("y")] {
        let want = run_fn(&mut off, protect.clone(), std::slice::from_ref(&arg));
        assert_eq!(run_fn(&mut on, protect.clone(), std::slice::from_ref(&arg)), want);
    }
    assert_eq!(on.trace, off.trace);
    assert_eq!(on.trace[0], ("h".into(), 7, true));
    assert_eq!(on.trace[1], ("mid".into(), 4, false));
}

/// `gen(n): for i = 1, n do yield(i * 2) end; return -1`, with `Yield` ops (`op`) or a yielding
/// native (`native`).
fn yielding_loop(via_native: bool) -> Value {
    let mut b = Builder::<Toy>::new("gen", 1, false);
    let (two, y) = (b.konst(num(2.0)), b.konst(native(n_yield)));
    b.abc(Op::Move, 1, 0, 0);
    b.load_int(2, 1).unwrap();
    b.load_int(3, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 1);
    let body = b.pc();
    if via_native {
        b.load_k(4, y);
        b.abc(Op::MulK, 5, 3, two as u8);
        b.abc(Op::Call, 4, 2, 1);
    } else {
        b.abc(Op::MulK, 4, 3, two as u8);
        b.abc(Op::Yield, 4, 2, 1);
    }
    b.jump_to(Op::ForNLoop, 1, None, body).unwrap();
    b.here(done).unwrap();
    b.load_int(4, -1).unwrap();
    b.abc(Op::Return, 4, 2, 0);
    func(build(b))
}

#[test]
fn coroutines_yield_from_compiled_frames_through_the_interpreter() {
    for via_native in [false, true] {
        for mode in [JitMode::Eager, JitMode::On] {
            let mut t = toy(mode);
            let g = yielding_loop(via_native);
            let n = 3000;
            let mut co = coroutine(&mut t, g.clone(), &[num(n as f64)]).unwrap();
            for i in 1..=n {
                match co.resume(&mut t, Resume::Next(Value::Nil)) {
                    Suspend::Yield(v) => assert_eq!(v, num(2.0 * i as f64)),
                    other => panic!("{via_native} {mode:?}: step {i}: {}", describe(other)),
                }
            }
            match co.resume(&mut t, Resume::Next(Value::Nil)) {
                Suspend::Done(v) => assert_eq!(v, num(-1.0)),
                other => panic!("{}", describe(other)),
            }
            assert!(proto_of(&g).jit.has_code(), "{via_native} {mode:?}");
            // Outside a coroutine the same code still refuses to yield.
            let e = run_fn(&mut t, g, &[num(2.0)]).unwrap_err();
            assert!(matches!(e, Value::Str(m) if m.contains("yield outside")));
        }
    }
}

/// `i = 0; while i < n do yield(i); i = i + 1 end; return i`: the counter is an integer on both sides of
/// the suspension.
#[test]
fn a_counter_keeps_its_kind_over_a_suspension() {
    for mode in [JitMode::Eager, JitMode::On] {
        let mut b = Builder::<Toy>::new("counting", 1, false);
        let one = b.konst(num(1.0));
        b.load_int(1, 0).unwrap();
        let head = b.pc();
        let exit = b.cmp_jump(Op::JumpIfGe, 1, 0, false);
        b.abc(Op::Move, 2, 1, 0);
        b.abc(Op::Yield, 2, 2, 1);
        b.abc(Op::AddK, 1, 1, one as u8);
        b.jump_to(Op::JumpBack, 0, None, head).unwrap();
        b.here(exit).unwrap();
        b.abc(Op::Return, 1, 2, 0);
        let g = func(build(b));
        let mut t = toy(mode);
        let n = 3000;
        let mut co = coroutine(&mut t, g.clone(), &[num(n as f64)]).unwrap();
        for i in 0..n {
            assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Yield(v) if v == num(i as f64)), "{mode:?} {i}");
        }
        assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Done(v) if v == num(n as f64)));
        assert!(proto_of(&g).jit.has_code(), "{mode:?}");
    }
}

#[test]
fn successive_yields_select_the_current_entry_even_after_a_tier_change() {
    let mut t = toy(JitMode::Eager);
    let mut b = Builder::<Toy>::new("several", 0, false);
    for k in 0..6 {
        b.load_int(0, k).unwrap();
        b.abc(Op::Yield, 0, 2, 1);
    }
    b.abc(Op::Return, 0, 1, 0);
    let g = func(build(b));
    assert!(jit::compile_now(&mut t, &proto_of(&g)));
    let mut co = coroutine(&mut t, g, &[]).unwrap();
    for k in 0..6 {
        t.jit = ToyJit(if k == 3 { JitMode::Off } else { JitMode::Eager });
        assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Yield(v) if v == num(k as f64)));
    }
    assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Done(Value::Nil)));
}

/// The bytecode has no calls, but an addition can reenter the VM on the same thread.
#[test]
fn yielding_leaf_can_call_from_a_slow_operation() {
    let mut t = toy(JitMode::Eager);
    let mut plus = Builder::<Toy>::new("plus", 2, false);
    let ten = plus.konst(num(10.0));
    plus.abc(Op::AddK, 2, 1, ten as u8);
    plus.abc(Op::Return, 2, 2, 0);
    let receiver = table(&[]);
    if let Value::Table(r) = &receiver {
        r.borrow_mut().map.insert("add".into(), func(build(plus)));
    }

    let mut b = Builder::<Toy>::new("send", 0, false);
    let one = b.konst(num(1.0));
    b.load_int(0, 0).unwrap();
    for _ in 0..2 {
        b.abc(Op::Yield, 0, 2, 2);
        b.abc(Op::AddK, 0, 0, one as u8);
    }
    b.abc(Op::Return, 0, 2, 0);
    let g = func(build(b));
    assert!(jit::compile_now(&mut t, &proto_of(&g)));
    for (first, want) in [(num(3.0), 4.0), (receiver, 11.0), (num(7.0), 8.0)] {
        let mut co = coroutine(&mut t, g.clone(), &[]).unwrap();
        assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Yield(v) if v == num(0.0)));
        assert!(matches!(co.resume(&mut t, Resume::Next(first)), Suspend::Yield(v) if v == num(want)));
        assert!(matches!(co.resume(&mut t, Resume::Next(num(20.0))), Suspend::Done(v) if v == num(21.0)));
    }
}

fn describe(s: Suspend<Value>) -> String {
    match s {
        Suspend::Yield(v) => format!("yield {v:?}"),
        Suspend::Await(v) => format!("await {v:?}"),
        Suspend::Done(v) => format!("done {v:?}"),
        Suspend::Throw(v) => format!("throw {v:?}"),
    }
}

/// Extension ops: the toy lowers none, so each exits to the interpreter at its pc and the loop
/// enters the code again at its next backedge.
#[test]
fn extension_ops_exit_to_the_interpreter() {
    // f(n): s = 0; for i = 1, n do s = EXT_ADDI(s, 2) end; return s
    let mut b = Builder::<Toy>::new("ext_loop", 1, false);
    b.load_int(1, 0).unwrap();
    b.abc(Op::Move, 2, 0, 0);
    b.load_int(3, 1).unwrap();
    b.load_int(4, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 2);
    let body = b.pc();
    b.ext(EXT_ADDI, 1, 1, 2);
    b.jump_to(Op::ForNLoop, 2, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    let mut t = toy(JitMode::Eager);
    assert_eq!(run_fn(&mut t, f.clone(), &[num(5000.0)]), Ok(vec![num(10_000.0)]));
    assert!(proto_of(&f).jit.has_code(), "structural exits do not retire code");
}

// ---- direct calls between compiled functions ------------------------------------------------

/// A closure over `p` whose upvalue cell 0 holds the closure itself.
fn self_closure(toy: &mut Toy, p: Rc<Proto<Toy>>) -> Value {
    let cell = toy.new_cell(Value::Nil);
    let f = Value::Func(Rc::new(Closure::new(p, Box::new([cell.clone()]))));
    Toy::cell_set(&cell, f.clone());
    f
}

/// `depth(n): if n < 1 then return 0 end return 1 + depth(n - 1)` (itself in upvalue cell 0).
fn depth_proto() -> Rc<Proto<Toy>> {
    let mut b = Builder::<Toy>::new("depth", 1, false);
    b.upvals(1);
    let one = b.konst(num(1.0));
    b.load_int(1, 1).unwrap();
    let small = b.cmp_jump(Op::JumpIfLt, 0, 1, false);
    b.abc(Op::GetUpvalCell, 1, 0, 0);
    b.abc(Op::SubK, 2, 0, one as u8);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::AddK, 1, 1, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    b.here(small).unwrap();
    b.load_int(1, 0).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    build(b)
}

fn run_depth(toy: &mut Toy, f: Value, args: &[Value], max: u32) -> Result<Vec<Value>, Value> {
    let mut th = Thread::new();
    th.set_max_depth(max);
    let r = call(toy, &mut th, f, args)?;
    let v = th.rets(r).to_vec();
    th.pop_rets(r);
    Ok(v)
}

#[test]
fn direct_calls_recurse_like_the_interpreter() {
    let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
    let (f_on, f_off) = (fib_closure(&mut on), fib_closure(&mut off));
    for n in [0.0, 1.0, 2.0, 7.0, 15.0, 22.0] {
        assert_eq!(run_fn(&mut on, f_on.clone(), &[num(n)]), run_fn(&mut off, f_off.clone(), &[num(n)]));
    }
    assert!(proto_of(&f_on).jit.has_code());
    // Deeper than the slab of direct-call frames: the rest goes through the interpreter's call.
    for mode in [JitMode::Eager, JitMode::On] {
        let mut t = toy(mode);
        let d = self_closure(&mut t, depth_proto());
        for n in [10.0, 127.0, 128.0, 129.0, 1000.0, 5000.0] {
            assert_eq!(run_fn(&mut t, d.clone(), &[num(n)]), Ok(vec![num(n)]), "{mode:?} {n}");
        }
    }
}

#[test]
fn direct_calls_hit_the_depth_limit() {
    for mode in [JitMode::Eager, JitMode::On, JitMode::Off] {
        let mut t = toy(mode);
        let d = self_closure(&mut t, depth_proto());
        // Frames: the call itself plus one per level.
        assert_eq!(run_depth(&mut t, d.clone(), &[num(398.0)], 400), Ok(vec![num(398.0)]), "{mode:?}");
        let e = run_depth(&mut t, d.clone(), &[num(400.0)], 400).unwrap_err();
        assert!(matches!(&e, Value::Str(m) if m.contains("stack overflow")), "{mode:?}: {e:?}");
        // The thread is usable after the overflow unwound every frame.
        assert_eq!(run_depth(&mut t, d, &[num(50.0)], 400), Ok(vec![num(50.0)]), "{mode:?}");
    }
}

/// `lvl3(x)` raises at line 30 (arithmetic on a string, or `error(x)` when `via_native`),
/// `lvl2(x)` calls it at line 20, `top(x)` calls `lvl2` at line 10 inside a handler.
fn three_levels(via_native: bool) -> Value {
    let mut c = Builder::<Toy>::new("lvl3", 1, false);
    let one = c.konst(num(1.0));
    let err = c.konst(native(n_error));
    c.line(30);
    if via_native {
        c.load_k(1, err);
        c.abc(Op::Move, 2, 0, 0);
        c.abc(Op::Call, 1, 2, 2);
        c.abc(Op::AddK, 1, 0, one as u8);
    } else {
        c.abc(Op::SubK, 1, 0, one as u8);
    }
    c.abc(Op::Return, 1, 2, 0);
    let lvl3 = func(build(c));
    let mut b = Builder::<Toy>::new("lvl2", 1, false);
    let k3 = b.konst(lvl3);
    b.line(20);
    b.load_k(1, k3);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::Return, 1, 2, 0);
    let lvl2 = func(build(b));
    let mut a = Builder::<Toy>::new("top", 1, false);
    let k2 = a.konst(lvl2);
    let caught = a.konst(s("caught"));
    a.line(10);
    let catch = a.jump(Op::PushHandler, 1);
    a.load_k(2, k2);
    a.abc(Op::Move, 3, 0, 0);
    a.abc(Op::Call, 2, 2, 2);
    a.abc(Op::PopHandler, 0, 0, 0);
    a.abc(Op::Return, 2, 2, 0);
    a.here(catch).unwrap();
    a.load_k(2, caught);
    a.abc(Op::Return, 1, 3, 0);
    func(build(a))
}

#[test]
fn throws_unwind_through_direct_call_frames() {
    for via_native in [false, true] {
        let f = three_levels(via_native);
        let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
        let args = if via_native {
            [num(4.0), num(5.0), s("boom"), num(6.0), s("again")]
        } else {
            [num(4.0), num(5.0), s("x"), num(6.0), s("y")]
        };
        for arg in args {
            let want = run_fn(&mut off, f.clone(), std::slice::from_ref(&arg));
            assert_eq!(run_fn(&mut on, f.clone(), std::slice::from_ref(&arg)), want, "{via_native} {arg:?}");
        }
        assert_eq!(on.trace, off.trace, "{via_native}: throw sites");
        assert!(!on.trace.is_empty());
        if !via_native {
            assert_eq!(on.trace[0], ("lvl3".into(), 30, true));
            assert_eq!(on.trace[1], ("lvl2".into(), 20, false));
            assert_eq!(on.trace[2], ("top".into(), 10, false));
        }
        assert!(proto_of(&f).jit.has_code());
    }
}

/// `body(n): s = 0; for i = 1, n do s = s + step(i) end; return s` where `step(i)` yields
/// `i * 2` (a `Yield` op, or the yielding native) and returns what the resume passes plus one.
fn yielding_callee(via_native: bool) -> Value {
    let mut st = Builder::<Toy>::new("step", 1, false);
    let (two, one, y) = (st.konst(num(2.0)), st.konst(num(1.0)), st.konst(native(n_yield)));
    if via_native {
        st.load_k(1, y);
        st.abc(Op::MulK, 2, 0, two as u8);
        st.abc(Op::Call, 1, 2, 2);
    } else {
        st.abc(Op::MulK, 1, 0, two as u8);
        st.abc(Op::Yield, 1, 2, 2);
    }
    st.abc(Op::AddK, 1, 1, one as u8);
    st.abc(Op::Return, 1, 2, 0);
    let step = func(build(st));
    let mut b = Builder::<Toy>::new("body", 1, false);
    let k = b.konst(step);
    b.load_int(1, 0).unwrap();
    b.abc(Op::Move, 2, 0, 0);
    b.load_int(3, 1).unwrap();
    b.load_int(4, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 2);
    let body = b.pc();
    b.load_k(5, k);
    b.abc(Op::Move, 6, 4, 0);
    b.abc(Op::Call, 5, 2, 2);
    b.abc(Op::Add, 1, 1, 5);
    b.jump_to(Op::ForNLoop, 2, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    func(build(b))
}

#[test]
fn coroutines_yield_from_directly_called_callees() {
    for via_native in [false, true] {
        for mode in [JitMode::Eager, JitMode::On] {
            let mut t = toy(mode);
            let g = yielding_callee(via_native);
            let n = 2000;
            let mut co = coroutine(&mut t, g.clone(), &[num(n as f64)]).unwrap();
            let mut sum = 0.0;
            let mut next = Value::Nil;
            for i in 1..=n {
                match co.resume(&mut t, Resume::Next(next)) {
                    Suspend::Yield(v) => assert_eq!(v, num(2.0 * i as f64), "{via_native} {mode:?} {i}"),
                    other => panic!("{via_native} {mode:?}: step {i}: {}", describe(other)),
                }
                next = num(i as f64 * 10.0);
                sum += i as f64 * 10.0 + 1.0;
            }
            match co.resume(&mut t, Resume::Next(next)) {
                Suspend::Done(v) => assert_eq!(v, num(sum), "{via_native} {mode:?}"),
                other => panic!("{}", describe(other)),
            }
            assert!(proto_of(&g).jit.has_code(), "{via_native} {mode:?}");
        }
    }
}

/// `twice(t)`: `return f(t), f(t)` with `f = guarded_add` (whose add guards its operands).
fn caller_of(f: Value) -> Value {
    let mut b = Builder::<Toy>::new("twice", 1, false);
    let k = b.konst(f);
    b.load_k(1, k);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 2);
    b.load_k(2, k);
    b.abc(Op::Move, 3, 0, 0);
    b.abc(Op::Call, 2, 2, 2);
    b.abc(Op::Return, 1, 3, 0);
    func(build(b))
}

fn forward_to(f: Value) -> Value {
    let mut b = Builder::<Toy>::new("forward", 1, false);
    let k = b.konst(f);
    b.load_k(1, k);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::Move, 0, 1, 0);
    b.abc(Op::Return, 0, 2, 0);
    func(build(b))
}

#[test]
fn nested_constant_calls_skip_frames_until_a_guard_or_debugger_intervenes() {
    let mut vm = toy(JitMode::Eager);
    let add = arithmetic_method(3, false);
    let wrapper = forward_to(add.clone());
    let outer = forward_to(wrapper.clone());
    assert_eq!(run_fn(&mut vm, outer.clone(), &[num(39.0)]), Ok(vec![num(42.0)]));
    assert!(proto_of(&outer).jit.has_code());
    assert_eq!(proto_of(&wrapper).tier.calls.get(), 0, "wrapper ran in place");
    assert_eq!(proto_of(&add).tier.calls.get(), 0, "inner arithmetic ran in place");
    assert!(debug::set_breakpoint(&proto_of(&add), 0));
    assert_eq!(run_fn(&mut vm, outer.clone(), &[num(4.0)]), Ok(vec![num(7.0)]));
    assert!(proto_of(&wrapper).jit.has_code(), "patching a nested target takes the real call");
    assert!(!proto_of(&add).jit.has_code());
    assert!(debug::clear_breakpoint(&proto_of(&add), 0));
    assert!(run_fn(&mut vm, outer, &[s("wrong")]).is_err());
}

#[test]
fn forwarding_wrapper_skips_its_frame_but_runs_the_effectful_target_once() {
    let mut vm = toy(JitMode::Eager);
    let add = guarded_add();
    let wrapper = forward_to(add.clone());
    let outer = forward_to(wrapper.clone());
    let table = table(&[num(2.0), num(3.0)]);
    t_set_n(&table, 0.0);
    for i in 1..=3 {
        assert_eq!(run_fn(&mut vm, outer.clone(), std::slice::from_ref(&table)), Ok(vec![num(5.0)]));
        assert_eq!(field(&table, "n"), num(i as f64));
    }
    assert!(proto_of(&outer).jit.has_code());
    assert!(proto_of(&add).jit.has_code());
    assert!(!proto_of(&wrapper).jit.has_code());
    assert!(debug::set_breakpoint(&proto_of(&wrapper), 0));
    assert_eq!(run_fn(&mut vm, outer, std::slice::from_ref(&table)), Ok(vec![num(5.0)]));
    assert_eq!(field(&table, "n"), num(4.0));
}

#[test]
fn forwarded_recursion_keeps_the_logical_depth_limit() {
    let mut vm = toy(JitMode::Eager);
    let recursive = self_closure(&mut vm, depth_proto());
    let outer = forward_to(forward_to(recursive));
    assert_eq!(run_depth(&mut vm, outer.clone(), &[num(9.0)], 12), Ok(vec![num(9.0)]));
    let err = run_depth(&mut vm, outer, &[num(10.0)], 12).unwrap_err();
    assert!(matches!(err, Value::Str(m) if m.contains("stack overflow")));
}

#[test]
fn inline_constant_prediction_is_guarded_across_a_control_flow_join() {
    // When the branch is taken, the nearest constant in bytecode order is wrong.
    let mut b = Builder::<Toy>::new("choose", 2, false);
    let first = b.konst(arithmetic_method(1, false));
    let second = b.konst(arithmetic_method(2, false));
    b.load_k(2, first);
    let jump = b.jump(Op::JumpIf, 0);
    b.load_k(2, second);
    b.here(jump).unwrap();
    b.abc(Op::Move, 3, 1, 0);
    b.abc(Op::Call, 2, 2, 2);
    b.abc(Op::Return, 2, 2, 0);
    let f = func(build(b));
    let mut vm = toy(JitMode::Eager);
    for (flag, n) in [(false, 42.0), (true, 41.0), (false, 42.0)] {
        assert_eq!(run_fn(&mut vm, f.clone(), &[Value::Bool(flag), num(40.0)]), Ok(vec![num(n)]));
    }
}

#[test]
fn deopts_inside_a_direct_callee_resume_in_the_interpreter() {
    let mut toy = toy(JitMode::Eager);
    let f = guarded_add();
    let twice = caller_of(f.clone());
    let t = table(&[num(2.0), num(3.0)]);
    t_set_n(&t, 0.0);
    assert_eq!(run_fn(&mut toy, twice.clone(), std::slice::from_ref(&t)), Ok(vec![num(5.0), num(5.0)]));
    assert_eq!(field(&t, "n"), num(2.0));
    let (pf, pt) = (proto_of(&f), proto_of(&twice));
    assert!(pf.jit.has_code() && pt.jit.has_code());
    // The callee's guard fails inside the direct call: the interpreter finishes the callee
    // (the ops before the guard ran once) and the caller.
    let u = table(&[s("a"), s("b")]);
    t_set_n(&u, 0.0);
    assert_eq!(run_fn(&mut toy, twice.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab"), s("ab")]));
    assert_eq!(field(&u, "n"), num(2.0));
    for i in 0..tier::DEOPT_LIMIT {
        assert_eq!(run_fn(&mut toy, twice.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab"), s("ab")]));
        assert_eq!(field(&u, "n"), num(2.0 * i as f64 + 4.0));
    }
    // Only the callee was widened and recompiled.
    assert_eq!(pf.jit.compiles(), 2);
    assert_eq!(pt.jit.compiles(), 1);
    assert_eq!(run_fn(&mut toy, twice.clone(), std::slice::from_ref(&u)), Ok(vec![s("ab"), s("ab")]));
    assert_eq!(run_fn(&mut toy, twice, std::slice::from_ref(&t)), Ok(vec![num(5.0), num(5.0)]));
}

/// Result counts the callee does not finish itself (`h_finish`), missing and extra arguments.
#[test]
fn direct_calls_place_results_and_arguments_like_the_interpreter() {
    // one(x, y): return x, y
    let mut c = Builder::<Toy>::new("two", 2, false);
    c.abc(Op::Return, 0, 3, 0);
    let two = func(build(c));
    // f(a, b): local p, q, r = two(a)          -- missing argument, three results wanted
    //          local m = two(a, b, 9)           -- extra argument, one result
    //          return p, q, r, m, two(b, a)     -- all results
    let mut b = Builder::<Toy>::new("f", 2, false);
    let k = b.konst(two);
    b.load_k(2, k);
    b.abc(Op::Move, 3, 0, 0);
    b.abc(Op::Call, 2, 2, 4);
    b.load_k(5, k);
    b.abc(Op::Move, 6, 0, 0);
    b.abc(Op::Move, 7, 1, 0);
    b.load_int(8, 9).unwrap();
    b.abc(Op::Call, 5, 4, 2);
    b.load_k(6, k);
    b.abc(Op::Move, 7, 1, 0);
    b.abc(Op::Move, 8, 0, 0);
    b.abc(Op::Call, 6, 3, 0);
    b.abc(Op::Return, 2, 0, 0);
    let f = func(build(b));
    let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
    for args in [[num(1.0), num(2.0)], [s("x"), num(3.0)]] {
        let want = run_fn(&mut off, f.clone(), &args);
        assert_eq!(want.as_ref().map(|v| v.len()), Ok(6));
        for _ in 0..3 {
            assert_eq!(run_fn(&mut on, f.clone(), &args), want);
        }
    }
}

/// A jump to the very next instruction still starts a block there (the code after it runs).
#[test]
fn jumps_to_the_next_instruction() {
    let mut b = Builder::<Toy>::new("next", 1, false);
    let one = b.konst(num(1.0));
    let j = b.jump(Op::Jump, 0);
    b.here(j).unwrap();
    b.abc(Op::AddK, 1, 0, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    let mut t = toy(JitMode::Eager);
    assert_eq!(run_fn(&mut t, f.clone(), &[num(4.0)]), Ok(vec![num(5.0)]));
    assert!(proto_of(&f).jit.has_code());
}

/// `attn::POLL` stops a running loop at its next backedge, natively and in the interpreter:
/// `Lang::safepoint` runs there once and the bit is consumed.
#[test]
fn poll_bits_reach_native_loops() {
    for mode in [JitMode::Eager, JitMode::Off] {
        let mut toy = toy(mode);
        let f = sum_loop();
        let mut th = Thread::new();
        th.request_attention(lumen_vm::bytecode::debug::attn::POLL);
        let r = call(&mut toy, &mut th, f.clone(), &[num(100.0)]).unwrap();
        assert_eq!(th.rets(r), &[num(5050.0)]);
        assert_eq!(toy.safepoints, 1, "{mode:?}");
        assert_eq!(th.attention(), 0);
        if mode == JitMode::Eager {
            assert!(proto_of(&f).jit.has_code());
        }
    }
}

fn mod_proto(k: Option<f64>) -> Value {
    let mut b = Builder::<Toy>::new("mod", 2, false);
    match k {
        Some(k) => {
            let kc = b.konst(num(k));
            b.abc(Op::ModK, 2, 0, kc as u8);
        }
        None => {
            b.abc(Op::Mod, 2, 0, 1);
        }
    }
    b.abc(Op::Return, 2, 2, 0);
    func(build(b))
}

fn same_bits(x: &Result<Vec<Value>, Value>, y: &Result<Vec<Value>, Value>) -> bool {
    match (x, y) {
        (Ok(a), Ok(b)) => match (a.as_slice(), b.as_slice()) {
            ([Value::Num(p)], [Value::Num(q)]) => (p.is_nan() && q.is_nan()) || p.to_bits() == q.to_bits(),
            _ => false,
        },
        _ => false,
    }
}

/// Float `%` in native code is `fmod` to the bit: signed zeros, NaN, infinities, fractions and
/// operands past 2^53 all agree with the interpreter and with Rust's `%`.
#[test]
fn float_mod_matches_fmod_to_the_bit() {
    let two53 = 9007199254740992.0f64;
    let vals = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        2.0,
        -2.0,
        3.0,
        -3.0,
        7.0,
        -7.0,
        10.0,
        0.5,
        -0.5,
        5.5,
        -5.5,
        1e-300,
        -1e-300,
        4503599627370497.0,
        two53 - 1.0,
        two53,
        -two53,
        two53 * 2.0,
        2f64.powi(63),
        -2f64.powi(63),
        2f64.powi(64),
        1e15 + 0.5,
        1e300,
        -1e300,
        f64::MAX,
        f64::MIN_POSITIVE,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    let (mut on, mut off) = (toy(JitMode::Eager), toy(JitMode::Off));
    let (f_on, f_off) = (mod_proto(None), mod_proto(None));
    for &a in &vals {
        for &b in &vals {
            let args = [num(a), num(b)];
            let (x, y) = (run_fn(&mut on, f_on.clone(), &args), run_fn(&mut off, f_off.clone(), &args));
            assert!(same_bits(&x, &y), "{a:?} % {b:?}: {x:?} vs {y:?}");
            assert!(same_bits(&x, &Ok(vec![num(a % b)])), "{a:?} % {b:?}: {x:?} vs {:?}", a % b);
        }
    }
    assert!(proto_of(&f_on).jit.has_code());
    for k in [1.0, -1.0, 3.0, -3.0, 0.0, -0.0, 2.5, 360.0, two53, f64::INFINITY, f64::NAN] {
        let (g_on, g_off) = (mod_proto(Some(k)), mod_proto(Some(k)));
        for &a in &vals {
            let args = [num(a), num(0.0)];
            let (x, y) = (run_fn(&mut on, g_on.clone(), &args), run_fn(&mut off, g_off.clone(), &args));
            assert!(same_bits(&x, &y), "{a:?} % K {k:?}: {x:?} vs {y:?}");
            assert!(same_bits(&x, &Ok(vec![num(a % k)])), "{a:?} % K {k:?}: {x:?}");
        }
    }
}

/// `f(n1, text, n2)`: a loop over `n1`, then a loop over `n2` whose register `R7` held `text`
/// before the loop and takes numbers inside it.
fn two_loops() -> Value {
    let mut b = Builder::<Toy>::new("two_loops", 3, false);
    let one = b.konst(num(1.0));
    b.load_int(3, 0).unwrap();
    b.abc(Op::Move, 4, 0, 0);
    b.load_int(5, 1).unwrap();
    b.load_int(6, 1).unwrap();
    let exit1 = b.jump(Op::ForNPrep, 4);
    let body1 = b.pc();
    b.abc(Op::Add, 3, 3, 6);
    b.jump_to(Op::ForNLoop, 4, None, body1).unwrap();
    b.here(exit1).unwrap();
    b.abc(Op::Move, 7, 1, 0);
    b.abc(Op::Move, 8, 2, 0);
    b.load_int(9, 1).unwrap();
    b.load_int(10, 1).unwrap();
    let exit2 = b.jump(Op::ForNPrep, 8);
    let body2 = b.pc();
    b.abc(Op::AddK, 7, 10, one as u8);
    b.abc(Op::Add, 3, 3, 7);
    b.jump_to(Op::ForNLoop, 8, None, body2).unwrap();
    b.here(exit2).unwrap();
    b.abc(Op::Return, 3, 2, 0);
    func(build(b))
}

#[test]
fn nested_loops_with_two_backedges_to_the_outer_header_keep_both_tails() {
    fn nested() -> Value {
        let mut b = Builder::<Toy>::new("nested_loops", 2, false);
        let one = b.konst(num(1.0));
        b.load_int(2, 0).unwrap();
        b.load_int(3, 0).unwrap();
        let outer = b.pc();
        let done = b.cmp_jump(Op::JumpIfLe, 0, 3, false);
        b.load_int(4, 3).unwrap();
        b.load_int(5, 1).unwrap();
        b.load_int(6, 1).unwrap();
        let exit = b.jump(Op::ForNPrep, 4);
        let inner = b.pc();
        b.abc(Op::Add, 2, 2, 6);
        b.jump_to(Op::ForNLoop, 4, None, inner).unwrap();
        b.here(exit).unwrap();
        b.abc(Op::SubK, 0, 0, one as u8);
        let tail = b.cmp_jump(Op::JumpIfLt, 0, 1, false);
        b.jump_to(Op::JumpBack, 0, None, outer).unwrap();
        b.here(tail).unwrap();
        b.abc(Op::AddK, 2, 2, one as u8);
        b.jump_to(Op::JumpBack, 0, None, outer).unwrap();
        b.here(done).unwrap();
        b.abc(Op::Return, 2, 2, 0);
        func(build(b))
    }
    for mode in [JitMode::Off, JitMode::On, JitMode::Eager, JitMode::AotOnly] {
        let mut vm = toy(mode);
        let f = nested();
        if mode == JitMode::AotOnly && !install_toy_image(&mut vm, &f, &nested()) {
            continue;
        }
        for (n, threshold) in [(12_000.0_f64, 4_000.0), (0.0, 0.0), (13.0, 0.0), (11.0, 30.0)] {
            let expected = 6.0 * n + n.min(threshold);
            let got = run_fn(&mut vm, f.clone(), &[num(n), num(threshold)]);
            assert_eq!(got, Ok(vec![num(expected)]), "{mode:?} {n} {threshold}");
        }
        assert_eq!(proto_of(&f).jit.has_code(), mode != JitMode::Off);
    }
}

/// A loop entry releases the slots of registers that are unboxed later, once and exactly.
#[test]
fn loop_entries_release_the_slots_of_registers_unboxed_later() {
    let f = two_loops();
    let text = Rc::new("kept".to_string());
    let arg = Value::Str(text.clone());
    let mut off = toy(JitMode::Off);
    for n1 in [0.0, 7.0] {
        let args = [num(n1), arg.clone(), num(10_000.0)];
        let want = run_fn(&mut off, f.clone(), &args);
        assert!(want.is_ok());
        for mode in [JitMode::On, JitMode::Eager] {
            let mut t = toy(mode);
            assert_eq!(run_fn(&mut t, f.clone(), &args), want, "{mode:?} {n1}");
        }
    }
    assert!(proto_of(&f).jit.has_code());
    drop(arg);
    assert_eq!(Rc::strong_count(&text), 1);
}

/// `f(text)`: copies `text` into registers 1..=6 (`clear` then sets them to nil), returns 7.
fn many_live_strings(clear: bool) -> Value {
    let mut b = Builder::<Toy>::new("many_live_strings", 1, false);
    for r in 1..=6 {
        b.abc(Op::Move, r, 0, 0);
    }
    if clear {
        b.abc(Op::LoadNil, 1, 5, 0);
    }
    b.load_int(7, 7).unwrap();
    b.abc(Op::Return, 7, 2, 0);
    func(build(b))
}

/// Returning, or clearing a range, with many registers holding counted values releases all
/// of them.
#[test]
fn many_counted_registers_are_released_together() {
    for clear in [false, true] {
        let f = many_live_strings(clear);
        let text = Rc::new("kept".to_string());
        let arg = Value::Str(text.clone());
        let want = run_fn(&mut toy(JitMode::Off), f.clone(), std::slice::from_ref(&arg));
        assert!(want.is_ok());
        for mode in [JitMode::On, JitMode::Eager] {
            let mut t = toy(mode);
            assert_eq!(run_fn(&mut t, f.clone(), std::slice::from_ref(&arg)), want, "{mode:?} {clear}");
        }
        assert!(proto_of(&f).jit.has_code());
        drop(arg);
        drop(want);
        assert_eq!(Rc::strong_count(&text), 1, "{clear}");
    }
}

/// `throwing_loop` whose handler returns the accumulator and the index the throw left in
/// registers the native code kept unboxed.
fn throwing_loop_state() -> Value {
    let mut b = Builder::<Toy>::new("throwing_loop_state", 2, false);
    let err = b.konst(native(n_error));
    let catch = b.jump(Op::PushHandler, 2);
    b.load_int(3, 0).unwrap();
    b.abc(Op::Move, 4, 0, 0);
    b.load_int(5, 1).unwrap();
    b.load_int(6, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 4);
    let body = b.pc();
    b.abc(Op::Add, 3, 3, 6);
    let skip = b.cmp_jump(Op::JumpIfEq, 6, 1, true);
    b.load_k(7, err);
    b.abc(Op::Move, 8, 3, 0);
    b.abc(Op::Call, 7, 2, 1);
    b.here(skip).unwrap();
    b.jump_to(Op::ForNLoop, 4, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::PopHandler, 0, 0, 0);
    b.abc(Op::Return, 3, 2, 0);
    b.here(catch).unwrap();
    b.abc(Op::Move, 7, 3, 0);
    b.abc(Op::Move, 8, 6, 0);
    b.abc(Op::Return, 7, 3, 0);
    func(build(b))
}

/// The shared helper-status exit writes the live unboxed registers back before the handler
/// reads them.
#[test]
fn status_exits_restore_unboxed_registers() {
    let f = throwing_loop_state();
    let mut off = toy(JitMode::Off);
    for mode in [JitMode::Eager, JitMode::On] {
        let mut t = toy(mode);
        for (n, k) in [(10.0, 4.0), (5000.0, 3000.0), (5000.0, -1.0)] {
            let want = run_fn(&mut off, f.clone(), &[num(n), num(k)]);
            assert!(want.is_ok());
            assert_eq!(run_fn(&mut t, f.clone(), &[num(n), num(k)]), want, "{mode:?} {n} {k}");
        }
    }
    assert!(proto_of(&f).jit.has_code());
}

// ---- checked moves: reads of a register that may hold a hole ---------------------------------

fn hole_fn(_: &mut Toy, _: &mut Thread<Toy>, _: NativeCall) -> Result<NativeRet, Value> {
    Ok(NativeRet::Return(0))
}

fn uninitialized() -> Result<Vec<Value>, Value> {
    Err(s("uninitialized"))
}

/// The result of `f(args)` interpreted and compiled (eagerly), which must agree.
fn both(f: &Value, args: &[Value]) -> Result<Vec<Value>, Value> {
    let want = run_fn(&mut toy(JitMode::Off), f.clone(), args);
    assert_eq!(run_fn(&mut toy(JitMode::Eager), f.clone(), args), want, "{args:?}");
    want
}

/// `f(c)`: `x = <hole>; if c then x = "a" else x = "b" end; return checked(x)`.
#[test]
fn checked_read_after_a_store_on_every_path() {
    let mut b = Builder::<Toy>::new("both_paths", 1, false);
    let (h, a, bb) = (b.konst(Value::Native(hole_fn)), b.konst(s("a")), b.konst(s("b")));
    b.load_k(1, h);
    let els = b.jump(Op::JumpIfNot, 0);
    b.load_k(1, a);
    let join = b.jump(Op::Jump, 0);
    b.here(els).unwrap();
    b.load_k(1, bb);
    b.here(join).unwrap();
    b.ext(EXT_CHECKED, 2, 1, 0);
    b.abc(Op::Return, 2, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[Value::Bool(true)]), Ok(vec![s("a")]));
    assert_eq!(both(&f, &[Value::Bool(false)]), Ok(vec![s("b")]));
}

/// `f(c)`: `x = <hole>; if c then x = "a" end; return checked(x)`: the check stays.
#[test]
fn checked_read_after_a_store_on_one_path_keeps_its_check() {
    let mut b = Builder::<Toy>::new("one_path", 1, false);
    let (h, a) = (b.konst(Value::Native(hole_fn)), b.konst(s("a")));
    b.load_k(1, h);
    let skip = b.jump(Op::JumpIfNot, 0);
    b.load_k(1, a);
    b.here(skip).unwrap();
    b.ext(EXT_CHECKED, 2, 1, 0);
    b.abc(Op::Return, 2, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[Value::Bool(true)]), Ok(vec![s("a")]));
    assert_eq!(both(&f, &[Value::Bool(false)]), uninitialized());
}

/// A hole copied to another register is still a hole there.
#[test]
fn a_copied_hole_stays_a_hole() {
    let mut b = Builder::<Toy>::new("copied", 1, false);
    let h = b.konst(Value::Native(hole_fn));
    b.load_k(1, h);
    b.abc(Op::Move, 2, 1, 0);
    b.ext(EXT_CHECKED, 3, 2, 0);
    b.abc(Op::Return, 3, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[Value::Nil]), uninitialized());
}

/// A store through a copy of an initialized register clears the hole.
#[test]
fn a_copied_value_initializes_the_target() {
    let mut b = Builder::<Toy>::new("copied_init", 1, false);
    let (h, a) = (b.konst(Value::Native(hole_fn)), b.konst(s("a")));
    b.load_k(1, h);
    b.load_k(2, a);
    b.abc(Op::Move, 1, 2, 0);
    b.ext(EXT_CHECKED, 3, 1, 0);
    b.abc(Op::Return, 3, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[Value::Nil]), Ok(vec![s("a")]));
}

/// `f(n)`: `x = <hole>; x = "s"; i = 0; while i < n do x = checked(x); i = i + 1 end; return x`:
/// the store before the loop reaches every read, through the backedge and the loop entry.
#[test]
fn checked_read_in_a_loop_after_a_store_before_it() {
    let mut b = Builder::<Toy>::new("loop_init", 1, false);
    let (h, sv, one) = (b.konst(Value::Native(hole_fn)), b.konst(s("s")), b.konst(num(1.0)));
    b.load_k(1, h);
    b.load_k(1, sv);
    b.load_int(2, 0).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGe, 2, 0, false);
    b.ext(EXT_CHECKED, 1, 1, 0);
    b.abc(Op::AddK, 2, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[num(0.0)]), Ok(vec![s("s")]));
    assert_eq!(both(&f, &[num(5000.0)]), Ok(vec![s("s")]));
}

/// `f(n)`: `x = <hole>; i = 0; while i < n do if i > 0 then y = checked(x) end; x = "s"; i = i + 1 end`:
/// the first turn skips the read and every later one follows a store, which the analysis cannot
/// know; the read keeps its check and the loop runs.
#[test]
fn checked_read_in_a_loop_that_the_analysis_cannot_prove() {
    let mut b = Builder::<Toy>::new("loop_late_init", 1, false);
    let (h, sv, one) = (b.konst(Value::Native(hole_fn)), b.konst(s("s")), b.konst(num(1.0)));
    b.load_k(1, h);
    b.load_int(2, 0).unwrap();
    b.load_int(4, 0).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGe, 2, 0, false);
    let first = b.cmp_jump(Op::JumpIfLe, 2, 4, false);
    b.ext(EXT_CHECKED, 3, 1, 0);
    b.here(first).unwrap();
    b.load_k(1, sv);
    b.abc(Op::AddK, 2, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[num(0.0)]), Ok(vec![Value::Native(hole_fn)]));
    assert_eq!(both(&f, &[num(5000.0)]), Ok(vec![s("s")]));
}

/// `f(n)`: `x = <hole>; i = 0; while i < n do y = checked(x); x = "s"; i = i + 1 end`: read before
/// the store on the first turn.
#[test]
fn checked_read_in_a_loop_before_its_store_throws() {
    let mut b = Builder::<Toy>::new("loop_read_first", 1, false);
    let (h, sv, one) = (b.konst(Value::Native(hole_fn)), b.konst(s("s")), b.konst(num(1.0)));
    b.load_k(1, h);
    b.load_int(2, 0).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGe, 2, 0, false);
    b.ext(EXT_CHECKED, 3, 1, 0);
    b.load_k(1, sv);
    b.abc(Op::AddK, 2, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[num(0.0)]), Ok(vec![Value::Native(hole_fn)]));
    assert_eq!(both(&f, &[num(3.0)]), uninitialized());
}

/// `f(n)`: `i = 0; while checked(i) < n do i = checked(i) + 1 end; return i`: the counter is an
/// integer (`JitSpec::num_ints`), and a checked read of it moves it as one.
#[test]
fn checked_read_of_an_integer_counter_compiles() {
    let mut b = Builder::<Toy>::new("checked_counter", 1, false);
    let one = b.konst(num(1.0));
    b.load_int(1, 0).unwrap();
    let head = b.pc();
    b.ext(EXT_CHECKED, 2, 1, 0);
    let exit = b.cmp_jump(Op::JumpIfGe, 2, 0, false);
    b.ext(EXT_CHECKED, 2, 1, 0);
    b.abc(Op::AddK, 1, 2, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    let f = func(build(b));
    assert_eq!(both(&f, &[num(0.0)]), Ok(vec![num(0.0)]));
    assert_eq!(both(&f, &[num(5000.0)]), Ok(vec![num(5000.0)]));
    assert!(proto_of(&f).jit.has_code());
}

/// `f(a, step, n)`: `n` times `a = (a + step) % k`, all of it on integers for as long as they are.
fn fed_back(k: f64) -> Value {
    let mut b = Builder::<Toy>::new("fed_back", 3, false);
    let (by, one) = (b.konst(num(k)), b.konst(num(1.0)));
    b.load_int(3, 0).unwrap();
    let head = b.pc();
    let exit = b.cmp_jump(Op::JumpIfGe, 3, 2, false);
    b.abc(Op::Add, 4, 0, 1);
    b.abc(Op::ModK, 0, 4, by as u8);
    b.abc(Op::AddK, 3, 3, one as u8);
    b.jump_to(Op::JumpBack, 0, None, head).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    func(build(b))
}

#[test]
fn a_remainder_fed_back_gives_the_same_on_integers() {
    for k in [1.0, 5.0, 8.0, 9973.0, 2147483648.0, -7.0, 2.5] {
        for a in [0.0, -0.0, 3.0, -3.0, 0.5, 9007199254740991.0, f64::INFINITY] {
            for step in [0.0, 1.0, -1.0, -5.0, 0.25, 9007199254740992.0, f64::NAN] {
                let f = fed_back(k);
                for n in [700, 1, 2, 7, 300] {
                    let mut want = a;
                    for _ in 0..n {
                        want = (want + step) % k;
                    }
                    let got = run_fn(&mut toy(JitMode::Eager), f.clone(), &[num(a), num(step), num(n as f64)]);
                    assert!(same_bits(&got, &Ok(vec![num(want)])), "{k} {a} {step} {n}: {got:?}, not {want}");
                }
                assert!(proto_of(&f).jit.has_code(), "{k} {a} {step}");
            }
        }
    }
}

/// `f(x)`: is `x` of one of `kinds`? `loop(x, n)`: how often it is in `n` turns.
#[test]
fn every_tier_tells_the_same_kind() {
    use lumen_vm::kind::*;
    let values = [
        Value::Nil,
        Value::Bool(true),
        num(1.5),
        s("a"),
        func({
            let mut b = Builder::<Toy>::new("other", 0, false);
            b.abc(Op::Return, 0, 1, 0);
            build(b)
        }),
        native(hole_fn),
        table(&[]),
    ];
    let sets = [
        Kinds::default(),
        Kinds::of(&[ON_NIL]),
        Kinds::of(&[ON_NUMBER, ON_INTEGER]),
        Kinds::of(&[ON_TEXT, ON_MAP]),
        Kinds::of(&[ON_FUNCTION]),
        Kinds::of(&[ON_FUNCTION, ON_NIL, ON_BOOL]).others(),
    ];
    for kinds in sets {
        for negate in [false, true] {
            let mut b = Builder::<Toy>::new("is", 1, false);
            b.abc(Op::IsKind, 1, 0, negate.into());
            b.aux(kinds.0);
            b.abc(Op::Return, 1, 2, 0);
            let f = func(build(b));

            let mut b = Builder::<Toy>::new("loop", 2, false);
            let one = b.konst(num(1.0));
            b.load_int(2, 0).unwrap();
            b.load_int(3, 0).unwrap();
            let head = b.pc();
            let exit = b.cmp_jump(Op::JumpIfGe, 3, 1, false);
            b.abc(Op::AddK, 3, 3, one as u8);
            b.abc(Op::IsKind, 4, 0, negate.into());
            b.aux(kinds.0);
            let not = b.jump(Op::JumpIfNot, 4);
            b.abc(Op::AddK, 2, 2, one as u8);
            b.here(not).unwrap();
            b.jump_to(Op::JumpBack, 0, None, head).unwrap();
            b.here(exit).unwrap();
            b.abc(Op::Return, 2, 2, 0);
            let looped = func(build(b));
            for (tag, v) in values.iter().enumerate() {
                let is = kinds.has(KINDS[tag]) != negate;
                assert_eq!(both(&f, std::slice::from_ref(v)), Ok(vec![Value::Bool(is)]), "{kinds:?} {tag}");
                assert_eq!(both(&looped, &[v.clone(), num(3000.0)]), Ok(vec![num(if is { 3000.0 } else { 0.0 })]), "{kinds:?} {tag}");
            }
            assert!(proto_of(&f).jit.has_code() && proto_of(&looped).jit.has_code());
        }
    }
}

/// The jumps of a loop this long lead over others.
#[test]
fn very_long_loops_run_interpreted() {
    const ADDS: usize = 36_000;
    let counted = |ops: usize| {
        let mut b = Builder::<Toy>::new("counted", 1, false);
        let one = b.konst(num(1.0));
        b.load_int(1, 0).unwrap();
        b.abc(Op::Move, 2, 0, 0);
        b.load_int(3, 1).unwrap();
        b.load_int(4, 1).unwrap();
        let none = b.jump(Op::ForNPrep, 2);
        let start = b.jump(Op::Jump, 0);
        b.here(none).unwrap();
        let exit = b.jump_far();
        b.here(start).unwrap();
        let body = b.pc();
        for _ in 0..ops {
            b.abc(Op::AddK, 1, 1, one as u8);
        }
        if ops == ADDS {
            let again = b.jump(Op::ForNLoop, 2);
            let done = b.jump(Op::Jump, 0);
            b.here(again).unwrap();
            let far = b.jump_far();
            b.patch(far, body).unwrap();
            b.here(done).unwrap();
        } else {
            b.jump_to(Op::ForNLoop, 2, None, body).unwrap();
        }
        b.here(exit).unwrap();
        b.abc(Op::Return, 1, 2, 0);
        func(build(b))
    };
    let endless = |ops: usize| {
        let mut b = Builder::<Toy>::new("endless", 1, false);
        let one = b.konst(num(1.0));
        b.load_int(1, 0).unwrap();
        let mut head = b.pc();
        for _ in 0..ops {
            b.abc(Op::AddK, 1, 1, one as u8);
        }
        let done = b.cmp_jump(Op::JumpIfGe, 1, 0, false);
        if ops == ADDS {
            let on = b.jump(Op::Jump, 0);
            let again = b.pc();
            let far = b.jump_far();
            b.patch(far, head).unwrap();
            b.here(on).unwrap();
            head = again;
        }
        b.jump_to(Op::JumpBack, 0, None, head).unwrap();
        b.here(done).unwrap();
        b.abc(Op::Return, 1, 2, 0);
        func(build(b))
    };
    for mode in [JitMode::On, JitMode::Eager] {
        for ops in [10, ADDS] {
            let mut toy = toy(mode);
            let (counted, endless) = (counted(ops), endless(ops));
            assert_eq!(run_fn(&mut toy, counted.clone(), &[num(3.0)]).unwrap(), [num(3.0 * ops as f64)], "{mode:?}");
            assert_eq!(run_fn(&mut toy, endless.clone(), &[num(2.5 * ops as f64)]).unwrap(), [num(3.0 * ops as f64)], "{mode:?}");
            if mode == JitMode::Eager && ops == ADDS {
                assert!(!proto_of(&counted).jit.has_code() && !proto_of(&endless).jit.has_code());
            }
        }
    }
}

#[test]
fn marked_calls_nest_a_bounded_number_of_frames() {
    thread_local! {
        static DEEPEST: Cell<usize> = const { Cell::new(0) };
    }
    fn note_depth(_: &mut Toy, th: &mut Thread<Toy>, _: NativeCall) -> Result<NativeRet, Value> {
        DEEPEST.set(DEEPEST.get().max(th.depth()));
        Ok(NativeRet::Return(0))
    }
    // count(n, acc): note_depth(); if n == 0 then return acc end; return count(n - 1, acc + 1)
    let count = |marked: u8| {
        let mut b = Builder::<Toy>::new("count", 2, false);
        b.upvals(1);
        let (one, note) = (b.konst(num(1.0)), b.konst(native(note_depth)));
        b.load_k(2, note);
        b.abc(Op::Call, 2, 1, 1);
        b.load_int(2, 0).unwrap();
        let rec = b.cmp_jump(Op::JumpIfEq, 0, 2, true);
        b.abc(Op::Return, 1, 2, 0);
        b.here(rec).unwrap();
        b.abc(Op::GetUpvalCell, 2, 0, 0);
        b.abc(Op::SubK, 3, 0, one as u8);
        b.abc(Op::AddK, 4, 1, one as u8);
        b.abc(Op::Call, 2, 3, 2);
        b.abc(Op::Return, 2, 2, marked);
        build(b)
    };
    for mode in [JitMode::Off, JitMode::On, JitMode::Eager] {
        let mut toy = toy(mode);
        let run = |toy: &mut Toy, marked: u8, n: f64| {
            let cell = toy.new_cell(Value::Nil);
            let f = Value::Func(Rc::new(Closure::new(count(marked), Box::new([cell.clone()]))));
            Toy::cell_set(&cell, f.clone());
            DEEPEST.set(0);
            let mut th = Thread::<Toy>::new();
            let r = call(toy, &mut th, f, &[num(n), num(0.0)]).unwrap();
            assert_eq!(th.rets(r), [num(n)], "{mode:?}");
            th.pop_rets(r);
            assert_eq!((th.depth(), th.top()), (0, 0), "{mode:?}");
            DEEPEST.get()
        };
        assert_eq!(run(&mut toy, 0, 100.0), 101, "{mode:?}");
        assert_eq!(run(&mut toy, 1, 5.0), 6, "{mode:?}");
        // The first frame and those of the eight calls that may wait.
        assert_eq!(run(&mut toy, 1, 5000.0), 9, "{mode:?}");
    }
}

/// `f(g, n)`: `s = 0; for i = 1, n do s = g(s) end; return s`.
fn call_loop() -> Value {
    let mut b = Builder::<Toy>::new("call_loop", 2, false);
    b.load_int(2, 0).unwrap();
    b.abc(Op::Move, 3, 1, 0);
    b.load_int(4, 1).unwrap();
    b.load_int(5, 1).unwrap();
    let exit = b.jump(Op::ForNPrep, 3);
    let body = b.pc();
    b.abc(Op::Move, 7, 0, 0);
    b.abc(Op::Move, 8, 2, 0);
    b.abc(Op::Call, 7, 2, 2);
    b.abc(Op::Move, 2, 7, 0);
    b.jump_to(Op::ForNLoop, 3, None, body).unwrap();
    b.here(exit).unwrap();
    b.abc(Op::Return, 2, 2, 0);
    func(build(b))
}

/// `g(x): return x + 1`, too short to compile for its own calls soon.
fn increment(vararg: bool) -> Value {
    let mut b = Builder::<Toy>::new("increment", 1, vararg);
    let one = b.konst(num(1.0));
    b.abc(Op::AddK, 1, 0, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    func(build(b))
}

#[test]
fn a_loop_on_a_coroutine_stays_native_until_its_callee_is_too() {
    let run = |g: &Value| {
        let f = call_loop();
        let mut t = toy(JitMode::On);
        let mut co = coroutine(&mut t, f.clone(), &[g.clone(), num(5000.0)]).unwrap();
        match co.resume(&mut t, Resume::Next(Value::Nil)) {
            Suspend::Done(v) => assert_eq!(v, num(5000.0)),
            other => panic!("{}", describe(other)),
        }
        proto_of(&f).jit.compiles()
    };
    let g = increment(false);
    assert_eq!(run(&g), 1);
    assert!(proto_of(&g).jit.has_code());
    // Native code never calls this one directly, so the loop is left to the interpreter.
    assert_eq!(run(&increment(true)), 2);
}

#[test]
fn a_leaf_native_throws_from_its_call_instruction_to_a_handler() {
    for mode in [JitMode::Off, JitMode::On, JitMode::Eager] {
        let mut vm = toy(mode);
        let mut b = Builder::<Toy>::new("protect", 1, false);
        let (f, no) = (b.konst(Value::Native(n_count)), b.konst(s("no error")));
        let catch = b.jump(Op::PushHandler, 1);
        b.load_k(2, f);
        b.abc(Op::Move, 3, 0, 0);
        let call = b.pc();
        b.abc(Op::Call, 2, 2, 1);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.load_k(1, no);
        b.abc(Op::Return, 1, 2, 0);
        b.here(catch).unwrap();
        b.abc(Op::Return, 1, 2, 0);
        let f = func(build(b));
        if mode == JitMode::Eager {
            assert!(jit::compile_now(&mut vm, &proto_of(&f)));
        }
        let thrown = s(&format!("fail of 1 at {call}"));
        for turn in 0..3000 {
            assert_eq!(run_fn(&mut vm, f.clone(), &[num(1.0)]), Ok(vec![s("no error")]), "{mode:?} {turn}");
            assert_eq!(run_fn(&mut vm, f.clone(), &[s("fail")]), Ok(vec![thrown.clone()]), "{mode:?} {turn}");
        }
        assert_eq!(vm.native_leaves, 6000, "{mode:?}");
    }
}

#[test]
fn an_uncaught_throw_of_a_leaf_native_ends_the_run() {
    for mode in [JitMode::Off, JitMode::On, JitMode::Eager] {
        for results in [1, 2] {
            let mut vm = toy(mode);
            let mut b = Builder::<Toy>::new("call", 1, false);
            let f = b.konst(Value::Native(n_count));
            b.load_k(1, f);
            b.abc(Op::Move, 2, 0, 0);
            let call = b.pc();
            b.abc(Op::Call, 1, 2, results);
            b.abc(Op::Return, 0, 1, 0);
            let f = func(build(b));
            if mode == JitMode::Eager {
                assert!(jit::compile_now(&mut vm, &proto_of(&f)));
            }
            for turn in 0..3000 {
                assert_eq!(run_fn(&mut vm, f.clone(), &[num(1.0)]), Ok(vec![]), "{mode:?} {turn}");
            }
            assert_eq!(run_fn(&mut vm, f.clone(), &[s("fail")]), Err(s(&format!("fail of 1 at {call}"))), "{mode:?}");
            assert_eq!(run_fn(&mut vm, f, &[num(1.0)]), Ok(vec![]), "{mode:?}");
            assert_eq!(vm.native_leaves, 3002, "{mode:?}");
        }
    }
}
