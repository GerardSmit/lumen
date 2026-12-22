//! The native extension helper runs fast and slow members in bytecode order.

#[path = "support/itoy.rs"]
mod itoy;

use itoy::*;
use lumen_vm::bytecode::{jit::JitMode, Builder, Op};

#[test]
fn fast_slow_fast_and_precise_throw() {
    for mode in [JitMode::Off, JitMode::Eager] {
        let mut toy = Toy { jit: ToyJit(mode), ..Toy::default() };
        for throws in [false, true] {
            toy.slow_adds = 0;
            let mut b = Builder::<Toy>::new("sequence", 1, false);
            b.line(10);
            b.ext(EXT_ADDI, 0, 0, 1);
            b.ext(EXT_ADDI, 0, 0, 2);
            b.ext(EXT_ADDI, 1, 0, 3); // the fast path only handles R0
            b.ext(EXT_ADDI, 0, 0, 4);
            if throws {
                b.line(20);
                b.ext(EXT_BAD, 0, 0, 0);
            }
            b.line(30);
            b.ext(EXT_ADDI, 0, 0, 5);
            b.abc(Op::Return, 0, 3, 0);
            let p = build(b);
            let result = run_fn(&mut toy, func(p.clone()), &[num(1.0)]);
            if throws {
                assert!(result.is_err());
                assert_eq!(toy.trace, [("sequence".to_owned(), 20, true)]);
            } else {
                assert_eq!(result.unwrap(), [num(13.0), num(7.0)]);
            }
            if mode == JitMode::Eager {
                assert!(p.jit.has_code());
            }
            // One slow member, plus a possible single initial helper when
            // the entry value is unboxed and cannot join the following run.
            assert!((1..=2).contains(&toy.slow_adds), "{}", toy.slow_adds);
        }
    }
}

#[test]
fn branch_can_enter_in_the_middle_of_adjacent_extensions() {
    let mut toy = Toy { jit: ToyJit(JitMode::Eager), ..Toy::default() };
    let mut b = Builder::<Toy>::new("jump", 2, false);
    let jump = b.jump(Op::JumpIf, 1);
    b.ext(EXT_ADDI, 0, 0, 1);
    b.ext(EXT_ADDI, 0, 0, 2);
    b.here(jump).unwrap();
    b.ext(EXT_ADDI, 0, 0, 4);
    b.ext(EXT_ADDI, 0, 0, 8);
    b.abc(Op::Return, 0, 2, 0);
    let p = build(b);
    let f = func(p.clone());
    for (flag, answer) in [(true, 13.0), (false, 16.0)] {
        assert_eq!(run_fn(&mut toy, f.clone(), &[num(1.0), Value::Bool(flag)]).unwrap(), [num(answer)]);
        assert!(p.jit.has_code());
    }
}

#[test]
fn retry_a_blocked_extension_without_replaying_completed_members() {
    use lumen_vm::bytecode::coroutine;
    use lumen_vm::exec::{Resume, Suspend};

    for mode in [JitMode::Off, JitMode::Eager] {
        for grouped in [false, true] {
            let mut toy = Toy { jit: ToyJit(mode), blocked_adds: 2, ..Toy::default() };
            let mut b = Builder::<Toy>::new("retry", 2, false);
            if grouped {
                b.ext(EXT_ADDI, 0, 0, 3);
            }
            b.ext(EXT_ADDI, 1, 0, 5);
            if grouped {
                b.ext(EXT_ADDI, 0, 0, 7);
            }
            b.abc(Op::Add, 0, 0, 1);
            b.abc(Op::Return, 0, 2, 0);
            let p = build(b);
            let mut co = coroutine(&mut toy, func(p.clone()), &[num(1.0), num(0.0)]).unwrap();
            for left in [1, 0] {
                assert!(matches!(co.resume(&mut toy, Resume::Next(num(999.0))), Suspend::Yield(Value::Nil)));
                assert_eq!(toy.blocked_adds, left);
            }
            let expected = num(if grouped { 20.0 } else { 7.0 });
            assert!(matches!(co.resume(&mut toy, Resume::Next(num(999.0))), Suspend::Done(v) if v == expected));
            if mode == JitMode::Eager {
                assert!(p.jit.has_code());
            }
        }
    }
}
