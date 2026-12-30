//! Constant folding (`Builder::fold`): folded prototypes compute what unfolded ones do, in the
//! interpreter and as native code, and lose the work.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;
use support::toy::*;

fn toy(mode: JitMode) -> Toy {
    Toy {
        jit: ToyJit(mode),
        ..Toy::default()
    }
}

/// The core operations of `p`, placeholders apart.
fn ops(p: &Proto<Toy>) -> Vec<Op> {
    p.insns().filter_map(|(_, i)| i.op()).filter(|&op| op != Op::Nop).collect()
}

/// Build `emit`'s function of `params` parameters, which are the only registers that are not
/// temporaries, with folding; check that it does what it does without, for every argument list.
fn folded(params: u8, emit: impl Fn(&mut Builder<Toy>), args: &[Vec<Value>]) -> Rc<Proto<Toy>> {
    let make = |fold: bool| {
        let mut b = Builder::<Toy>::new("folded", params, false);
        emit(&mut b);
        if fold {
            b.fold(Fold { temps: params as usize, entries: Vec::new() });
        }
        build(b)
    };
    let (plain, p) = (make(false), make(true));
    for mode in [JitMode::Off, JitMode::Eager] {
        let mut vm = toy(mode);
        for a in args {
            // As text, which tells -0 from 0 and takes NaN for equal.
            let want = format!("{:?}", run_fn(&mut vm, func(plain.clone()), a));
            assert_eq!(format!("{:?}", run_fn(&mut vm, func(p.clone()), a)), want, "{a:?} {mode:?}\n{}", p.disassemble());
        }
    }
    p
}

#[test]
fn arithmetic_becomes_one_constant_operand() {
    // r0 * (2 / 4)
    let p = folded(
        1,
        |b| {
            let (two, four) = (b.konst(num(2.0)), b.konst(num(4.0)));
            b.load_k(1, two);
            b.load_k(2, four);
            b.abc(Op::Div, 1, 1, 2);
            b.abc(Op::Mul, 1, 0, 1);
            b.abc(Op::Return, 1, 2, 0);
        },
        &[vec![num(10.0)], vec![num(f64::NAN)], vec![Value::str("x")]],
    );
    assert_eq!(ops(&p), [Op::MulK, Op::Return]);
}

#[test]
fn results_are_exact() {
    for (op, x, y) in [
        (Op::Mul, 0.0, -1.0),
        (Op::Div, 1.0, 0.0),
        (Op::Div, 0.0, 0.0),
        (Op::Add, 0.1, 0.2),
        (Op::Pow, 2.0, 0.5),
        (Op::Lt, f64::NAN, 1.0),
        (Op::Ne, f64::NAN, f64::NAN),
        (Op::Eq, 0.0, -0.0),
    ] {
        let p = folded(
            0,
            |b| {
                let (x, y) = (b.konst(num(x)), b.konst(num(y)));
                b.load_k(0, x);
                b.load_k(1, y);
                b.abc(op, 0, 0, 1);
                b.abc(Op::Return, 0, 2, 0);
            },
            &[vec![]],
        );
        assert_eq!(ops(&p).len(), 2, "{op:?}\n{}", p.disassemble());
    }
    let p = folded(
        0,
        |b| {
            b.load_int(0, 0).unwrap();
            b.abc(Op::Neg, 0, 0, 0);
            b.abc(Op::Not, 1, 0, 0);
            b.abc(Op::Return, 0, 3, 0);
        },
        &[vec![]],
    );
    assert!(!ops(&p).iter().any(|op| matches!(op, Op::Neg | Op::Not)));
}

#[test]
fn what_the_language_declines_still_runs() {
    let p = folded(
        0,
        |b| {
            let (x, one) = (b.konst(Value::str("x")), b.konst(num(1.0)));
            b.load_k(0, x);
            b.load_k(1, one);
            b.abc(Op::Sub, 0, 0, 1);
            b.abc(Op::Return, 0, 2, 0);
        },
        &[vec![]],
    );
    assert!(run_fn(&mut toy(JitMode::Off), func(p), &[]).is_err());
}

#[test]
fn constant_branches_drop_the_dead_side() {
    for cond in [false, true] {
        let p = folded(
            0,
            |b| {
                b.abc(Op::LoadBool, 0, cond as u8, 0);
                let other = b.jump(Op::JumpIfNot, 0);
                b.load_int(0, 1).unwrap();
                let end = b.jump(Op::Jump, 0);
                b.here(other).unwrap();
                b.load_int(0, 2).unwrap();
                b.here(end).unwrap();
                b.abc(Op::Return, 0, 2, 0);
            },
            &[vec![]],
        );
        assert_eq!(ops(&p), [Op::LoadInt, Op::Return]);
        assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[]), Ok(vec![num(if cond { 1.0 } else { 2.0 })]));
    }
}

#[test]
fn constant_compare_and_jump() {
    for (x, negate) in [(1.0, false), (1.0, true), (3.0, false), (f64::NAN, false), (f64::NAN, true)] {
        let p = folded(
            0,
            |b| {
                let (x, two) = (b.konst(num(x)), b.konst(num(2.0)));
                b.load_k(0, x);
                b.load_k(1, two);
                let l = b.cmp_jump(Op::JumpIfLt, 0, 1, negate);
                b.load_int(0, 10).unwrap();
                b.abc(Op::Return, 0, 2, 0);
                b.here(l).unwrap();
                b.load_int(0, 20).unwrap();
                b.abc(Op::Return, 0, 2, 0);
            },
            &[vec![]],
        );
        assert!(!ops(&p).contains(&Op::JumpIfLt));
    }
}

/// A register a loop changes is no constant inside it, though a constant enters the loop.
#[test]
fn loops_forget_what_they_enter_with() {
    let p = folded(
        0,
        |b| {
            b.load_int(0, 0).unwrap();
            let head = b.pc();
            b.load_int(1, 1).unwrap();
            b.abc(Op::Add, 0, 0, 1);
            b.load_int(1, 5).unwrap();
            b.jump_to(Op::JumpIfLt, 0, Some(1), head).unwrap();
            b.abc(Op::Return, 0, 2, 0);
        },
        &[vec![]],
    );
    assert!(ops(&p).contains(&Op::AddK));
    assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[]), Ok(vec![num(5.0)]));
}

#[test]
fn handlers_keep_what_they_read() {
    let p = folded(
        0,
        |b| {
            let (two, f) = (b.konst(num(2.0)), b.konst(Value::Native(n_error)));
            b.load_k(0, two);
            let h = b.jump(Op::PushHandler, 1);
            b.abc(Op::Add, 2, 0, 0);
            b.load_k(3, f);
            b.abc(Op::Move, 4, 2, 0);
            b.abc(Op::Call, 3, 2, 1);
            b.abc(Op::PopHandler, 0, 0, 0);
            b.abc(Op::Return, 2, 2, 0);
            b.here(h).unwrap();
            b.abc(Op::Return, 0, 3, 0);
        },
        &[vec![]],
    );
    assert!(!ops(&p).contains(&Op::Add));
    assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[]), Ok(vec![num(2.0), num(4.0)]));
}

#[test]
fn live_lines_keep_an_instruction() {
    let p = folded(
        0,
        |b| {
            b.line(1);
            b.abc(Op::LoadBool, 0, 0, 0);
            b.line(2);
            let l = b.jump(Op::JumpIfNot, 0);
            b.line(3);
            b.load_int(0, 1).unwrap();
            b.abc(Op::Return, 0, 2, 0);
            b.here(l).unwrap();
            b.line(4);
            b.load_int(0, 2).unwrap();
            b.abc(Op::Return, 0, 2, 0);
        },
        &[vec![]],
    );
    let lines: Vec<u32> = p.lines.iter().map(|l| l.1).collect();
    assert_eq!(lines, [1, 2, 4]);
}

/// An error after folded code still has its line.
#[test]
fn errors_keep_their_line() {
    let p = folded(
        1,
        |b| {
            b.line(1);
            b.load_int(1, 2).unwrap();
            b.load_int(2, 3).unwrap();
            b.abc(Op::Add, 1, 1, 2);
            b.line(2);
            b.abc(Op::Add, 1, 0, 1);
            b.line(3);
            b.abc(Op::Return, 1, 2, 0);
        },
        &[vec![num(1.0)], vec![Value::Nil]],
    );
    let mut vm = toy(JitMode::Off);
    assert!(run_fn(&mut vm, func(p), &[Value::Nil]).is_err());
    assert_eq!(vm.trace, [("folded".to_string(), 2, true)]);
}

#[test]
fn extension_operations_fold_and_their_targets_move() {
    let p = folded(
        1,
        |b| {
            b.load_int(1, 1).unwrap();
            b.ext(EXT_ADDI, 1, 1, 3);
            b.ext(EXT_JNIL, 0, 0, 0);
            let aux = b.pc();
            b.aux(aux as u32 + 3);
            b.abc(Op::Add, 1, 1, 0);
            b.abc(Op::Return, 1, 2, 0);
            b.abc(Op::Return, 1, 2, 0);
        },
        &[vec![num(5.0)], vec![Value::Nil]],
    );
    assert!(!p.insns().any(|(_, i)| i.opcode() == EXT_ADDI));
    assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[num(5.0)]), Ok(vec![num(9.0)]));
}

/// Registers below `Fold::temps` are the program's own: a debugger may change them.
#[test]
fn variables_are_left_alone() {
    let mut b = Builder::<Toy>::new("variables", 0, false);
    b.load_int(0, 1).unwrap();
    b.load_int(1, 2).unwrap();
    b.abc(Op::Add, 2, 0, 1);
    b.abc(Op::Return, 2, 2, 0);
    b.fold(Fold { temps: 2, entries: Vec::new() });
    assert_eq!(ops(&build(b)), [Op::LoadInt, Op::LoadInt, Op::Add, Op::Return]);
}

/// Code control can enter on its own stays, and is found again.
#[test]
fn entries_stay() {
    let mut b = Builder::<Toy>::new("entries", 0, false);
    b.abc(Op::LoadBool, 0, 1, 0);
    let l = b.jump(Op::JumpIf, 0);
    b.load_int(0, 1).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    b.here(l).unwrap();
    b.load_int(0, 2).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    let entry = b.pc();
    b.load_int(0, 3).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    b.fold(Fold { temps: 0, entries: vec![entry] });
    assert_eq!(ops(&build(b)), [Op::LoadInt, Op::Return, Op::LoadInt, Op::Return]);
}

#[test]
fn shared_exits_keep_side_entries_and_source_lines() {
    for lines in [false, true] {
        let mut b = Builder::<Toy>::new("exit", 0, false);
        b.line(1);
        b.abc(Op::LoadBool, 0, 1, 0);
        let mut jumps = vec![b.jump(Op::JumpIf, 0)];
        let mut entries = Vec::new();
        for i in 0..1024 {
            if lines {
                b.line(i + 2);
            }
            entries.push(b.pc());
            jumps.push(b.jump(Op::Jump, 0));
        }
        b.line(1026);
        for jump in jumps {
            b.here(jump).unwrap();
        }
        b.load_int(0, 42).unwrap();
        b.abc(Op::Return, 0, 2, 0);
        b.fold(Fold { temps: 0, entries });
        let p = build(b);
        assert_eq!(ops(&p), [Op::LoadInt, Op::Return]);
        assert_eq!(p.lines.len(), if lines { 1026 } else { 2 });
        assert_eq!(p.line_at(0), 1);
        assert_eq!(p.line_at(p.code.len() - 1), 1026);
        assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[]), Ok(vec![num(42.0)]));
    }
}

/// Integers fold with the language's integer operations; an overflow is left to the slow path.
#[test]
fn integers() {
    use support::itoy as int;
    for (x, y, folds) in [(20, 22, true), (i64::MAX, 1, false)] {
        let mut b = Builder::<int::Toy>::new("integers", 0, false);
        let (x, y) = (b.konst(int::Value::Int(x)), b.konst(int::Value::Int(y)));
        b.load_k(0, x);
        b.load_k(1, y);
        b.abc(Op::Add, 0, 0, 1);
        b.abc(Op::Return, 0, 2, 0);
        b.fold(Fold { temps: 0, entries: Vec::new() });
        let p = int::build(b);
        let adds = p.insns().any(|(_, i)| matches!(i.op(), Some(Op::Add | Op::AddK)));
        assert_eq!(adds, !folds);
        let r = int::run_fn(&mut int::Toy::default(), int::func(p), &[]);
        assert_eq!(r, Ok(vec![if folds { int::Value::Int(42) } else { int::Value::Num(i64::MAX as f64 + 1.0) }]));
    }
}


fn with_copies(emit: impl Fn(&mut Builder<Toy>)) -> Rc<Proto<Toy>> {
    let mut b = Builder::<Toy>::new("copies", 2, false);
    emit(&mut b);
    b.fold_with_copies(Fold { temps: 2, entries: Vec::new() });
    build(b)
}

#[test]
fn forward_into_both_inputs_and_constant_forms() {
    let p = with_copies(|b| {
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::Move, 3, 1, 0);
        b.abc(Op::Sub, 2, 2, 3);
        b.abc(Op::Move, 3, 2, 0);
        let k = b.konst(num(7.0));
        b.load_k(4, k);
        b.abc(Op::Mul, 3, 3, 4);
        b.abc(Op::Return, 3, 2, 0);
    });
    assert_eq!(ops(&p), [Op::Sub, Op::MulK, Op::Return]);
    for mode in [JitMode::Off, JitMode::Eager] {
        assert_eq!(run_fn(&mut toy(mode), func(p.clone()), &[num(4.0), num(2.0)]), Ok(vec![num(14.0)]));
    }
}

#[test]
fn copy_propagation_matches_unfolded_register_programs() {
    fn make(mut seed: u32, policy: u8) -> Rc<Proto<Toy>> {
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut b = Builder::<Toy>::new("random_copies", 3, false);
        for r in 3..8 {
            b.abc(Op::Move, r, next() % 3, 0);
        }
        for line in 1..=4 {
            b.line(line);
            let skip = b.cmp_jump(Op::JumpIfLt, next() % 8, next() % 8, next() & 1 != 0);
            for _ in 0..5 {
                let (d, x, y) = (next() % 8, next() % 8, next() % 8);
                match next() % 6 {
                    0 => { b.load_int(d, (next() % 9) as i64).unwrap(); }
                    1 => { b.abc(Op::Add, d, x, y); }
                    2 => { b.abc(Op::Sub, d, x, y); }
                    _ => { b.abc(Op::Move, d, x, 0); }
                }
            }
            b.here(skip).unwrap();
            let tmp = 3 + next() % 5;
            b.abc(Op::Add, tmp, next() % 8, next() % 8);
            b.abc(Op::Move, next() % 3, tmp, 0);
        }
        b.abc(Op::Return, 0, 4, 0);
        let f = Fold { temps: 3, entries: Vec::new() };
        match policy {
            0 => {}
            1 => { b.fold_with_copies(f); }
            _ => { b.fold_with_private_locals(f); }
        }
        build(b)
    }

    let mut vm = toy(JitMode::Off);
    for seed in 0..256 {
        let before = make(seed, 0);
        let versions = [make(seed, 1), make(seed, 2)];
        for x in [-2.0, -0.0, 1.0, f64::NAN] {
            let args = [num(x), num(1.0), num(-1.0)];
            let want = run_fn(&mut vm, func(before.clone()), &args);
            for after in &versions {
                let got = run_fn(&mut vm, func(after.clone()), &args);
                assert_eq!(format!("{got:?}"), format!("{want:?}"), "seed {seed}\n{}\n{}", before.disassemble(), after.disassemble());
            }
        }
    }
}

#[test]
fn private_slots_can_cross_arithmetic_only_until_a_clobber() {
    for case in 0..4 {
        let mut b = Builder::<Toy>::new("two_reads", 2, false);
        b.line(1);
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::Sub, 3, 2, 1);
        match case {
            1 => { b.abc(Op::Move, 0, 1, 0); }
            2 => { b.line(2); }
            3 => { b.abc(Op::Add, 3, 2, 3); }
            _ => {}
        }
        b.abc(Op::Mul, 3, 3, 1);
        b.abc(Op::Add, 3, 3, 2);
        b.abc(Op::Return, 3, 2, 0);
        b.fold_with_private_locals(Fold { temps: 2, entries: Vec::new() });
        let p = build(b);
        assert_eq!(p.insn(0).unwrap().op() == Some(Op::Move), case != 0, "case {case}");
        for mode in [JitMode::Off, JitMode::Eager] {
            let got = run_fn(&mut toy(mode), func(p.clone()), &[num(4.0), num(2.0)]);
            assert_eq!(got, Ok(vec![num(if case == 3 { 16.0 } else { 8.0 })]));
        }
    }
}

#[test]
fn exception_edges_replace_only_the_catch_slot() {
    for slot in [0, 2] {
        let p = with_copies(|b| {
            let f = b.konst(Value::Native(n_error));
            let h = b.jump(Op::PushHandler, slot);
            b.abc(Op::Move, 2, 0, 0);
            b.abc(Op::Sub, 3, 2, 1);
            b.load_k(4, f);
            b.abc(Op::Move, 5, 1, 0);
            b.abc(Op::Call, 4, 2, 1);
            b.abc(Op::PopHandler, 0, 0, 0);
            b.ext(EXT_ADDI, 2, 3, 7);
            b.abc(Op::Return, 2, 2, 0);
            b.here(h).unwrap();
            b.abc(Op::Return, 2, 2, 0);
        });
        let saved = p.insns().any(|(_, i)| i.op() == Some(Op::Move) && i.a() == 2);
        assert_eq!(saved, slot != 2);
        for mode in [JitMode::Off, JitMode::Eager] {
            let got = run_fn(&mut toy(mode), func(p.clone()), &[num(11.0), num(3.0)]);
            assert_eq!(got, Ok(vec![num(if slot == 2 { 3.0 } else { 11.0 })]));
        }
    }

    // Reaching the catch normally does not install an exception. Its
    // register is still live on that edge.
    let p = with_copies(|b| {
        let h = b.jump(Op::PushHandler, 2);
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::Sub, 3, 2, 1);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.here(h).unwrap();
        b.abc(Op::Return, 2, 2, 0);
    });
    assert!(ops(&p).contains(&Op::Move));
    assert_eq!(run_fn(&mut toy(JitMode::Off), func(p), &[num(11.0), num(3.0)]), Ok(vec![num(11.0)]));
}

#[test]
fn a_later_catch_does_not_keep_dead_temporaries_in_the_prefix() {
    let p = with_copies(|b| {
        let c = b.konst(num(3.0));
        b.abc(Op::Move, 2, 0, 0);
        b.load_k(3, c);
        b.abc(Op::Sub, 2, 2, 3);
        b.abc(Op::Move, 0, 2, 0);
        // The catch can see the new values of R2 and R3 only.
        b.abc(Op::Move, 2, 1, 0);
        b.abc(Op::Move, 3, 0, 0);
        let h = b.jump(Op::PushHandler, 4);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::Return, 0, 2, 0);
        b.here(h).unwrap();
        b.abc(Op::Return, 2, 3, 0);
    });
    let sub = p.insn(0).unwrap();
    assert_eq!((sub.op(), sub.a(), sub.b()), (Some(Op::SubK), 0, 0));
    for mode in [JitMode::Off, JitMode::Eager] {
        assert_eq!(run_fn(&mut toy(mode), func(p.clone()), &[num(11.0), num(5.0)]), Ok(vec![num(8.0)]));
    }
}

#[test]
fn backwards_jumps_can_carry_a_handler_into_an_earlier_block() {
    let p = with_copies(|b| {
        let error = b.konst(Value::Native(n_error));
        let setup = b.jump(Op::Jump, 0);
        let body = b.pc();
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::Sub, 3, 2, 1);
        b.load_k(4, error);
        b.abc(Op::Move, 5, 1, 0);
        b.abc(Op::Call, 4, 2, 1);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::Return, 3, 2, 0);
        let relay = b.pc();
        b.jump_to(Op::JumpBack, 0, None, body).unwrap();
        b.here(setup).unwrap();
        let h = b.jump(Op::PushHandler, 0);
        b.jump_to(Op::JumpBack, 0, None, relay).unwrap();
        b.here(h).unwrap();
        b.abc(Op::Return, 2, 2, 0);
    });
    assert!(p.insns().any(|(_, i)| i.op() == Some(Op::Move) && i.a() == 2));
    for mode in [JitMode::Off, JitMode::Eager] {
        assert_eq!(run_fn(&mut toy(mode), func(p.clone()), &[num(11.0), num(3.0)]), Ok(vec![num(11.0)]));
    }
}

#[test]
fn copies_back_across_handler_setup_respect_normal_entries_and_lines() {
    for case in 0..3 {
        let mut b = Builder::<Toy>::new("catch", 2, false);
        b.line(1);
        b.abc(Op::Sub, 2, 0, 1);
        let edge = (case == 1).then(|| b.jump(Op::JumpIf, 1));
        b.abc(Op::Move, 0, 2, 0);
        if let Some(edge) = edge {
            b.here(edge).unwrap();
        }
        let h = b.jump(Op::PushHandler, 2);
        if case == 2 {
            b.line(2);
        }
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.here(h).unwrap();
        b.abc(Op::Return, 2, 2, 0);
        b.fold_with_private_locals(Fold { temps: 2, entries: Vec::new() });
        let p = build(b);
        assert_eq!(p.insns().any(|(_, i)| i.op() == Some(Op::Move) && i.a() == 2), case != 0);
        for mode in [JitMode::Off, JitMode::Eager] {
            let got = run_fn(&mut toy(mode), func(p.clone()), &[num(11.0), num(3.0)]);
            assert_eq!(got, Ok(vec![num(if case == 1 { 11.0 } else { 8.0 })]));
        }
    }
}

#[test]
fn unused_result_copies_leave_the_call_and_its_effects_intact() {
    fn counted(vm: &mut Toy, th: &mut Thread<Toy>, call: NativeCall) -> Result<NativeRet, Value> {
        vm.math_calls += 1;
        let Some(Value::Num(n)) = th.arg(&call, 0) else { return Err(Value::str("bad input")) };
        th.push(num(n.floor()));
        Ok(NativeRet::Return(1))
    }

    for live in [false, true] {
        let p = with_copies(|b| {
            let floor = b.konst(Value::Native(counted));
            b.load_k(3, floor);
            b.abc(Op::Move, 4, 0, 0);
            b.abc(Op::Call, 3, 2, 2);
            b.abc(Op::Move, 2, 3, 0);
            let take = b.jump(Op::JumpIf, 1);
            b.abc(Op::Return, 0, 2, 0);
            b.here(take).unwrap();
            b.abc(Op::Return, if live { 2 } else { 0 }, 2, 0);
        });
        assert!(p.insns().any(|(_, i)| i.op() == Some(Op::Call) && i.c() == 2));
        assert_eq!(p.insns().any(|(_, i)| i.op() == Some(Op::Move) && i.a() == 2), live);
        for mode in [JitMode::Off, JitMode::Eager] {
            let mut vm = toy(mode);
            let got = run_fn(&mut vm, func(p.clone()), &[num(11.25), num(1.0)]);
            assert_eq!(got, Ok(vec![num(if live { 11.0 } else { 11.25 })]));
            assert_eq!(vm.math_calls, 1);
            assert!(run_fn(&mut vm, func(p.clone()), &[Value::str("bad"), num(1.0)]).is_err());
        }
    }
}

#[test]
fn result_copy_can_reuse_an_input_but_not_a_live_temporary() {
    let p = with_copies(|b| {
        b.abc(Op::Sub, 2, 0, 1);
        b.abc(Op::Move, 1, 2, 0);
        b.abc(Op::Return, 1, 2, 0);
    });
    assert_eq!(ops(&p), [Op::Sub, Op::Return]);
    assert_eq!(p.insn(0).unwrap().a(), 1);
    for mode in [JitMode::Off, JitMode::Eager] {
        assert_eq!(run_fn(&mut toy(mode), func(p.clone()), &[num(4.0), num(2.0)]), Ok(vec![num(2.0)]));
    }

    for case in 0..3 {
        let p = with_copies(|b| {
            b.line(1);
            let edge = (case == 1).then(|| b.jump(Op::JumpIf, 0));
            b.abc(Op::Add, 2, 0, 1);
            if let Some(edge) = edge {
                b.here(edge).unwrap();
            }
            if case == 2 {
                b.line(2);
            }
            b.abc(Op::Move, 0, 2, 0);
            b.abc(Op::Return, if case == 0 { 2 } else { 0 }, 2, 0);
        });
        assert!(ops(&p).contains(&Op::Move), "case {case}");
    }
}

#[test]
fn forwarded_branch_operands_preserve_negation_and_liveness_on_both_edges() {
    for negate in [false, true] {
        let p = with_copies(|b| {
            b.abc(Op::Move, 2, 0, 0);
            b.abc(Op::Move, 3, 1, 0);
            let taken = b.cmp_jump(Op::JumpIfLt, 2, 3, negate);
            b.abc(Op::Return, 0, 2, 0);
            b.here(taken).unwrap();
            b.abc(Op::Return, 1, 2, 0);
        });
        assert_eq!(ops(&p), [Op::JumpIfLt, Op::Return, Op::Return]);
        for mode in [JitMode::Off, JitMode::Eager] {
            let v = run_fn(&mut toy(mode), func(p.clone()), &[num(1.0), num(2.0)]);
            assert_eq!(v, Ok(vec![num(if negate { 1.0 } else { 2.0 })]));
        }
    }

    for live_on_taken in [false, true] {
        let p = with_copies(|b| {
            b.abc(Op::Move, 2, 0, 0);
            let taken = b.jump(Op::JumpIf, 2);
            b.abc(Op::Return, if live_on_taken { 1 } else { 2 }, 2, 0);
            b.here(taken).unwrap();
            b.abc(Op::Return, if live_on_taken { 2 } else { 1 }, 2, 0);
        });
        assert!(ops(&p).contains(&Op::Move));
    }
}

#[test]
fn copies_stop_at_other_uses_clobbers_targets_and_source_lines() {
    for case in 0..4 {
        let p = with_copies(|b| {
            b.line(1);
            let edge = (case == 2).then(|| b.jump(Op::JumpIf, 0));
            b.abc(Op::Move, 2, 0, 0);
            if case == 1 {
                b.abc(Op::Move, 0, 1, 0);
            }
            if let Some(edge) = edge {
                b.patch(edge, b.pc()).unwrap();
            }
            if case == 3 {
                b.line(2);
            }
            b.abc(Op::Add, 3, 2, 1);
            if case == 0 {
                b.abc(Op::Add, 3, 3, 2);
            }
            b.abc(Op::Return, 3, 2, 0);
        });
        assert!(ops(&p).contains(&Op::Move), "case {case}");
    }
}

#[test]
fn numeric_leaf_preserves_aliases_and_declines_missing_values_and_breakpoints() {
    let mut b = Builder::<Toy>::new("expression", 2, false);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Mul, 0, 0, 1);
    b.abc(Op::Sub, 0, 0, 2);
    b.abc(Op::Return, 0, 2, 0);
    let p = build(b);
    let leaf = NumericLeaf::prepare(&p, 2).unwrap();
    assert_eq!(leaf.eval(&[num(4.0), num(3.0)]), Some(num(8.0)));
    assert_eq!(leaf.eval_numbers(4.0, 3.0), Some(num(8.0)));
    assert_eq!(NumericLeaf::direct(&p, 2, &[num(4.0), num(3.0)]), Some(num(8.0)));
    assert_eq!(NumericLeaf::direct(&p, 1, &[num(4.0), num(3.0)]), None);
    assert_eq!(leaf.eval(&[num(4.0)]), None);
    assert_eq!(leaf.eval(&[Value::str("4"), num(3.0)]), None);
    assert!(debug::set_breakpoint(&p, 0));
    assert_eq!(leaf.eval(&[num(4.0), num(3.0)]), None);
    assert_eq!(leaf.eval_numbers(4.0, 3.0), None);
    assert_eq!(NumericLeaf::direct(&p, 2, &[num(4.0), num(3.0)]), None);
    assert!(NumericLeaf::prepare(&p, 2).is_none());
    assert!(debug::clear_breakpoint(&p, 0));
    assert_eq!(NumericLeaf::direct(&p, 2, &[num(4.0), num(3.0)]), Some(num(8.0)));
    let weak = Rc::downgrade(&p);
    drop(leaf);
    drop(p);
    assert!(weak.upgrade().is_none());
}

#[test]
fn numeric_leaf_handles_comparisons_and_rejects_branches() {
    let mut b = Builder::<Toy>::new("cmp", 1, false);
    let zero = b.konst(num(0.0));
    b.load_k(1, zero);
    b.abc(Op::Le, 2, 0, 1);
    b.abc(Op::Return, 2, 2, 0);
    let p = build(b);
    let leaf = NumericLeaf::prepare(&p, 1).unwrap();
    assert_eq!(leaf.eval(&[num(-0.0)]), Some(Value::Bool(true)));
    assert_eq!(leaf.eval(&[num(f64::NAN)]), Some(Value::Bool(false)));
    let mut b = Builder::<Toy>::new("branch", 1, false);
    let end = b.jump(Op::JumpIf, 0);
    b.load_int(0, 4).unwrap();
    b.patch(end, b.pc()).unwrap();
    b.abc(Op::Return, 0, 2, 0);
    assert!(NumericLeaf::prepare(&build(b), 1).is_none());
}


#[test]
fn unboxed_leaf_accepts_a_comparison_after_one_operation_and_checks_arity() {
    let mut b = Builder::<Toy>::new("test", 2, false);
    b.load_int(2, 2).unwrap();
    b.abc(Op::Mul, 3, 0, 2);
    b.abc(Op::Lt, 2, 1, 3);
    b.abc(Op::Return, 2, 2, 0);
    let leaf = NumericLeaf::prepare(&build(b), 2).unwrap();
    for x in [-0.0, 0.0, 3.0, -7.5, f64::NAN, f64::INFINITY] {
        assert_eq!(leaf.eval_numbers(x, 2.0), Some(Value::Bool(2.0 < x * 2.0)));
    }
    let mut b = Builder::<Toy>::new("third", 3, false);
    b.abc(Op::Return, 2, 2, 0);
    let leaf = NumericLeaf::prepare(&build(b), 3).unwrap();
    assert_eq!(leaf.eval_numbers(4.0, 3.0), None);
    assert_eq!(leaf.eval(&[num(4.0), num(3.0), num(7.0)]), Some(num(7.0)));
}

#[test]
fn unboxed_binary_leaf_preserves_input_order_and_declines_a_third_operand() {
    for (x, y, expected) in [(0, 1, Some(3.0)), (1, 0, Some(-3.0)), (0, 0, Some(0.0)), (2, 1, None)] {
        let mut b = Builder::<Toy>::new("pair", 3, false);
        b.abc(Op::Sub, 3, x, y);
        b.abc(Op::Return, 3, 2, 0);
        let leaf = NumericLeaf::prepare(&build(b), 3).unwrap();
        assert_eq!(leaf.eval_numbers(7.0, 4.0), expected.map(num));
    }
}

#[test]
fn guarded_numeric_path_only_handles_the_proven_return() {
    for negate in [true, false] {
        let mut b = Builder::<Toy>::new("guard", 2, false);
        let edge = b.cmp_jump(Op::JumpIfLt, 0, 1, negate);
        b.abc(Op::Sub, 2, 1, 0);
        let done = b.jump(Op::Jump, 0);
        b.here(edge).unwrap();
        b.load_int(2, 42).unwrap();
        b.here(done).unwrap();
        b.abc(Op::Return, 2, 2, 0);
        let p = build(b);
        let leaf = NumericLeaf::prepare(&p, 2).unwrap();
        for (x, y) in [(1.0, 2.0), (3.0, 0.0), (2.0, 2.0), (f64::NAN, 1.0)] {
            let got = leaf.eval_pair(&num(x), &num(y));
            assert_eq!(got.is_some(), (x < y) == negate);
            if let Some(v) = got {
                assert_eq!(v.num().to_bits(), (y - x).to_bits());
            }
        }
        assert_eq!(leaf.eval_pair(&Value::Nil, &num(3.0)), None);
    }
}

#[test]
fn bounded_numeric_calls_check_depth_entry_count_and_each_live_binding() {
    // f(n,x) = n <= 0 ? x : f(n-1,x+1) + g(n-1,x-1)
    let mut b = Builder::<Toy>::new("tree", 2, false);
    b.upvals(2);
    b.load_int(2, 0).unwrap();
    let edge = b.cmp_jump(Op::JumpIfLe, 0, 2, true);
    b.abc(Op::Return, 1, 2, 0);
    b.here(edge).unwrap();
    b.load_int(2, 1).unwrap();
    b.abc(Op::GetUpval, 3, 0, 0);
    b.abc(Op::Sub, 4, 0, 2);
    b.abc(Op::Add, 5, 1, 2);
    b.abc(Op::Call, 3, 3, 2);
    b.abc(Op::GetUpvalCell, 4, 1, 0);
    b.abc(Op::Sub, 5, 0, 2);
    b.abc(Op::Sub, 6, 1, 2);
    b.abc(Op::Call, 4, 3, 2);
    b.abc(Op::Add, 3, 3, 4);
    b.abc(Op::Return, 3, 2, 0);
    let p = build(b);
    let eval = |n, calls, depth, live| {
        NumericLeaf::direct_in(&p, 2, &[num(n), num(3.0)], CallBudget::new(calls, depth), |load| {
            live || load.b() == 0
        })
    };
    assert_eq!(eval(0.0, 1, 1, false), Some((num(3.0), 1)));
    assert_eq!(eval(3.0, 15, 4, true), Some((num(24.0), 15)));
    assert_eq!(eval(3.0, 15, 4, false), None);
    assert_eq!(eval(3.0, 14, 4, true), None);
    assert_eq!(eval(3.0, 15, 3, true), None);
    assert_eq!(eval(f64::NAN, 1_000, 1_000, true), None);
    assert_eq!(eval(4.0, 31, 5, true), Some((num(48.0), 31)));
}

#[test]
fn a_function_that_calls_what_runs_needs_no_proof_that_it_is_itself() {
    // f(n) = n <= 0 ? n : f(n-1) + n
    let mut b = Builder::<Toy>::new("sum", 1, false);
    b.load_int(1, 0).unwrap();
    let edge = b.cmp_jump(Op::JumpIfLe, 0, 1, true);
    b.abc(Op::Return, 0, 2, 0);
    b.here(edge).unwrap();
    b.load_int(1, 1).unwrap();
    b.abc(Op::Running, 2, 0, 0);
    b.abc(Op::Sub, 3, 0, 1);
    b.abc(Op::Call, 2, 2, 2);
    b.abc(Op::Add, 2, 2, 0);
    b.abc(Op::Return, 2, 2, 0);
    let p = build(b);
    let eval = |n, calls| NumericLeaf::direct_in(&p, 1, &[num(n)], CallBudget::new(calls, 100), |_| false);
    assert_eq!(eval(0.0, 1), Some((num(0.0), 1)));
    assert_eq!(eval(4.0, 5), Some((num(10.0), 5)));
    assert_eq!(eval(4.0, 4), None);
}
