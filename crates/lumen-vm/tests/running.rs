//! `Op::Running`, the function that runs, on the toy language: in functions that are called in every way
//! there is, interpreted and as native code.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;
use lumen_vm::exec::{Resume, Suspend};
use support::toy::*;

const MODES: [JitMode; 3] = [JitMode::Off, JitMode::Eager, JitMode::On];

fn toy(mode: JitMode) -> Toy {
    Toy { jit: ToyJit(mode), ..Toy::default() }
}

fn native(f: NativeFn) -> Value {
    Value::Native(f)
}

/// `f(..): return itself`, with as many arguments as a call has when `any`.
fn itself(params: u8, any: bool) -> Value {
    let mut b = Builder::<Toy>::new("itself", params, any);
    b.abc(Op::Running, params, 0, 0);
    b.abc(Op::Return, params, 2, 0);
    func(build(b))
}

/// `depth(n): if n < 1 then return 0 end return 1 + depth(n - 1)`.
fn depth() -> Value {
    let mut b = Builder::<Toy>::new("depth", 1, false);
    let one = b.konst(num(1.0));
    b.load_int(1, 1).unwrap();
    let small = b.cmp_jump(Op::JumpIfLt, 0, 1, false);
    b.abc(Op::Running, 1, 0, 0);
    b.abc(Op::SubK, 2, 0, one as u8);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::AddK, 1, 1, one as u8);
    b.abc(Op::Return, 1, 2, 0);
    b.here(small).unwrap();
    b.load_int(1, 0).unwrap();
    b.abc(Op::Return, 1, 2, 0);
    func(build(b))
}

#[test]
fn a_function_calls_itself() {
    for mode in MODES {
        let mut t = toy(mode);
        let f = depth();
        for n in [0.0, 1.0, 10.0, 129.0, 1000.0, 5000.0] {
            assert_eq!(run_fn(&mut t, f.clone(), &[num(n)]), Ok(vec![num(n)]), "{mode:?} {n}");
        }
        let Value::Func(c) = &f else { unreachable!() };
        assert_eq!(Rc::strong_count(c), 1, "{mode:?}");
    }
}

#[test]
fn any_number_of_arguments() {
    for mode in MODES {
        let mut t = toy(mode);
        for (params, any) in [(0, false), (2, false), (0, true), (2, true)] {
            let f = itself(params, any);
            for n in [0, 1, 2, 3, 300] {
                let args: Vec<Value> = (0..n).map(|i| num(i as f64)).collect();
                for _ in 0..3 {
                    assert_eq!(run_fn(&mut t, f.clone(), &args), Ok(vec![f.clone()]), "{mode:?} {params} {any} {n}");
                }
            }
        }
    }
}

/// The function of a frame that took the place of another one's, with and without a value that lives as
/// long as it.
#[test]
fn after_a_tail_call() {
    for mode in MODES {
        let mut t = toy(mode);
        for owned in [false, true] {
            // f(owner, g, x): return g(x)
            let mut b = Builder::<Toy>::new("tail", 3, false);
            b.abc(Op::TailCall, 1, 2, owned as u8);
            let f = func(build(b));
            for any in [false, true] {
                let g = itself(1, any);
                let args = [Value::table(), g.clone(), num(7.0)];
                for _ in 0..3 {
                    assert_eq!(run_fn(&mut t, f.clone(), &args), Ok(vec![g.clone()]), "{mode:?} {owned} {any}");
                }
            }
        }
    }
}

/// `f(n)`: yields itself `n` times and returns itself.
fn yields(n: i64) -> Value {
    let mut b = Builder::<Toy>::new("yields", 0, false);
    b.load_int(0, n).unwrap();
    b.load_int(1, 1).unwrap();
    b.load_int(2, 1).unwrap();
    let done = b.jump(Op::ForNPrep, 0);
    let body = b.pc();
    b.abc(Op::Running, 3, 0, 0);
    b.abc(Op::Yield, 3, 2, 1);
    b.jump_to(Op::ForNLoop, 0, None, body).unwrap();
    b.here(done).unwrap();
    b.abc(Op::Running, 3, 0, 0);
    b.abc(Op::Return, 3, 2, 0);
    func(build(b))
}

#[test]
fn in_a_coroutine() {
    for mode in MODES {
        let mut t = toy(mode);
        let f = yields(200);
        let mut co = coroutine(&mut t, f.clone(), &[]).unwrap();
        for _ in 0..200 {
            assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Yield(v) if v == f), "{mode:?}");
        }
        assert!(matches!(co.resume(&mut t, Resume::Next(Value::Nil)), Suspend::Done(v) if v == f), "{mode:?}");
    }
}

/// A call of the code alone: the function is what the caller says.
#[test]
fn of_a_call_that_names_it() {
    for mode in MODES {
        let mut t = toy(mode);
        let f = itself(1, false);
        let Value::Func(c) = &f else { unreachable!() };
        let mut th = Thread::<Toy>::new();
        let name = Value::str("the function");
        for _ in 0..3 {
            // SAFETY: `f` outlives the call.
            let r = unsafe { call_closure(&mut t, &mut th, Rc::as_ptr(c), name.clone(), [num(1.0)].into_iter()) }.unwrap();
            assert_eq!(th.rets(r), [name.clone()], "{mode:?}");
            th.pop_rets(r);
        }
    }
}

/// A function that is made and called in a loop, whose code may run in place there.
#[test]
fn in_place() {
    fn same(_: &mut Toy, th: &mut Thread<Toy>, c: NativeCall) -> Result<NativeRet, Value> {
        let [a, b] = th.args(&c) else { panic!("two arguments") };
        let v = num(if a == b { 1.0 } else { 0.0 });
        th.push(v);
        Ok(NativeRet::Return(1))
    }
    for mode in MODES {
        let mut t = toy(mode);
        let g = itself(0, false);
        // f(g, n): s = 0; for i = 1, n do s = s + same(g(), g) end; return s
        let mut b = Builder::<Toy>::new("calls", 2, false);
        let k = b.konst(native(same));
        b.load_int(2, 0).unwrap();
        b.abc(Op::Move, 3, 1, 0);
        b.load_int(4, 1).unwrap();
        b.load_int(5, 1).unwrap();
        let done = b.jump(Op::ForNPrep, 3);
        let body = b.pc();
        b.abc(Op::Move, 7, 0, 0);
        b.abc(Op::Call, 7, 1, 2);
        b.load_k(6, k);
        b.abc(Op::Move, 8, 0, 0);
        b.abc(Op::Call, 6, 3, 2);
        b.abc(Op::Add, 2, 2, 6);
        b.jump_to(Op::ForNLoop, 3, None, body).unwrap();
        b.here(done).unwrap();
        b.abc(Op::Return, 2, 2, 0);
        let f = func(build(b));
        assert_eq!(run_fn(&mut t, f, &[g, num(5000.0)]), Ok(vec![num(5000.0)]), "{mode:?}");
    }
}
