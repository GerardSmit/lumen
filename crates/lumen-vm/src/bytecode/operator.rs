//! Suspending a thread in a function that an operator called, such as a metamethod, or a native.
//!
//! A language's hook for an instruction calls that function on the host's stack, in a dispatch loop of
//! its own ([`call_operator`]). A thread that has to stop there cannot leave the hook where it is, so it
//! gives the hook up: the loop takes its frames off the thread ([`Thread::set_aside`]) and ends with an
//! error that only stands for that, which the hook passes on. The loop below puts them back on top of the
//! frame with the instruction ([`put_back`]), where they are like the frames of a call, and suspends the
//! thread, or does the same if it runs for an operator itself. When the function returns, [`finish`] does
//! what was left of the instruction, with [`Lang::finish_operator`] for the part of the hook.
//!
//! A native that calls a function is given up in the same way if it can go on after that. It leaves a value
//! that says how ([`Thread::native_left`]), and [`Lang::finish_native`] does the rest.

use super::thread::{call1, Frame, Thread};
use super::{Closure, Insn, Lang, Op, Proto, CMP_NEGATE};

/// The function of an operator that the thread was suspended in has this many results for its caller, less
/// what the hook told of the rest ([`Thread::operator_left`]). It gives all it has, like any other negative
/// number says.
const WANT: i32 = -2;

/// Whether a function with so many results for its caller is that of an operator ([`WANT`]).
#[inline(always)]
pub(super) fn finishes<L: Lang>(want: i32) -> bool {
    L::YIELD_AT_POLL && want <= WANT
}

/// The frames of a function that an operator called, on the way to the loop below.
pub(super) struct Aside<L: Lang> {
    frames: Vec<Frame<L>>,
    top: usize,
    /// What the thread is suspended with.
    value: L::Value,
    left: u32,
    /// What the native that called the function goes on with.
    native: Option<L::Value>,
}

/// An instruction whose operator called a function in which the thread was suspended.
pub struct Operator<'a, L: Lang> {
    pub insn: Insn,
    /// Its op without the kinds of the operands; `None` for an extension op.
    pub op: Option<Op>,
    pub proto: &'a Proto<L>,
    pub closure: &'a Closure<L>,
    /// Register 0 of its frame (absolute slot).
    pub base: usize,
    /// What the hook gave [`Thread::operator_left`].
    pub left: u32,
}

/// Run `run`, in which the hook of an instruction calls the function of its operator, and nothing else. The
/// thread may be suspended in that function: the hook then gets an error that it has to pass on without
/// looking at it, and [`Lang::finish_operator`] does the rest later.
#[inline(always)]
pub fn in_operator<L: Lang, R>(lang: &mut L, th: &mut Thread<L>, run: impl FnOnce(&mut L, &mut Thread<L>) -> R) -> R {
    th.operators += 1;
    let r = run(lang, th);
    th.operators -= 1;
    r
}

/// [`call1`] of the function of an operator (see [`in_operator`]).
pub fn call_operator<L: Lang>(lang: &mut L, th: &mut Thread<L>, f: L::Value, args: &[L::Value]) -> Result<L::Value, L::Value> {
    in_operator(lang, th, |lang, th| call1(lang, th, f, args))
}

impl<L: Lang> Thread<L> {
    /// Whether every loop that runs on the thread but the first runs for an operator, so that it can be
    /// suspended where it is.
    #[inline(always)]
    pub(super) fn unwinds(&self) -> bool {
        self.nest == 1 + self.operators
    }

    /// Whether the running function can suspend the thread.
    pub fn may_suspend(&self) -> bool {
        self.yieldable && self.unwinds()
    }

    /// Whether the function that was called last has suspended the thread, so that the hook or native that
    /// called it has to give up.
    pub fn suspending(&self) -> bool {
        self.aside.is_some()
    }

    /// From [`Lang::call_native`] when a native that [`in_operator`] ran for has to give up: `v` goes in the
    /// place of the native, where [`Lang::finish_native`] finds it.
    pub fn native_left(&mut self, v: L::Value) {
        if let Some(aside) = &mut self.aside {
            aside.native = Some(v);
        }
    }

    /// Whether the running function was called, however far below, for an operator or by a native.
    pub fn in_operator(&self) -> bool {
        self.operators != 0 || self.finishing && self.frames.iter().any(|f| finishes::<L>(f.want))
    }

    /// From the hook of an instruction that passes on an error of [`call_operator`]: `left` says what it had
    /// still to do with the result, for [`Operator::left`]. It is 0 where the hook does not tell.
    pub fn operator_left(&mut self, left: u32) {
        if let Some(aside) = &mut self.aside {
            aside.left = left;
        }
    }

    /// Take the frames from `stop` on, those of the loop of an operator, off the thread, which is suspended
    /// with `value`: the error that the loop ends with.
    #[cold]
    pub(super) fn set_aside(&mut self, stop: usize, value: L::Value) -> L::Value {
        let frames = self.frames[stop..].to_vec();
        self.frames.truncate(stop);
        // Their registers stay where they are: nothing runs until the frames are back.
        let top = std::mem::replace(&mut self.top, frames[0].func as usize);
        self.aside = Some(Box::new(Aside { frames, top, value, left: 0, native: None }));
        L::Value::default()
    }

    /// Put the frames that were taken off back on top of the innermost one, whose instruction at `at` was given
    /// up: what the thread is suspended with.
    #[cold]
    pub(super) fn put_back(&mut self, at: usize) -> L::Value {
        let mut aside = self.aside.take().expect("frames taken off the thread");
        let f = self.frames.last_mut().expect("the frame of the operator");
        let start = f.proto().insn_start(at);
        let insn = f.proto().insn(start).expect("the instruction of the operator");
        f.pc = start as u32 + insn.len as u32;
        if let Some(native) = aside.native {
            let func = f.base as usize + callee(&insn).expect("a call of a native");
            self.stack[func] = native;
        }
        aside.frames[0].want = WANT - aside.left as i32;
        for f in aside.frames {
            self.frames.push(f);
        }
        self.top = aside.top;
        self.finishing = true;
        aside.value
    }
}

/// The register with what `insn` calls, if it is a call.
fn callee(insn: &Insn) -> Option<usize> {
    match insn.op().map(Op::untyped) {
        Some(Op::Call | Op::CallWide) => Some(insn.a()),
        Some(Op::ForGenCall) => Some(insn.a() + 3),
        _ => None,
    }
}

/// The function of an operator, whose frame `done` is gone, left `count` results where it was: finish the
/// instruction, which the innermost frame is behind. An error comes with the pc of the instruction.
#[cold]
#[inline(never)]
pub(super) fn finish<L: Lang>(lang: &mut L, th: &mut Thread<L>, done: Frame<L>, count: usize) -> Result<(), (L::Value, usize)> {
    let func = done.func as usize;
    let given = th.stack[func..func + count].iter_mut().map(std::mem::take).collect();
    let f = *th.frames.last().expect("the frame of the operator");
    let pc = f.pc as usize;
    (th.top, th.floor) = (f.extent as usize, f.base as usize);
    // SAFETY: the closure lives while its frame does.
    let closure = unsafe { &*f.closure };
    let (proto, base) = (&*closure.proto, f.base as usize);
    let at = proto.insn_start(pc - 1);
    let insn = proto.insn(at).expect("the instruction of the operator");
    let op = insn.op().map(Op::untyped);
    if let Some(func) = callee(&insn) {
        let func = base + func;
        let n = lang.finish_native(th, func, given).map_err(|e| (e, at))?;
        let want = if op == Some(Op::ForGenCall) { insn.c() as i32 } else { insn.c() as i32 - 1 };
        // SAFETY: the results of the native are the top `n` slots.
        unsafe { super::run::finish_native(th, func, n, want) };
        return Ok(());
    }
    let of = Operator { insn, op, proto, closure, base, left: (WANT - done.want) as u32 };
    let v = lang.finish_operator(th, of, given).map_err(|e| (e, at))?;
    let mut jump = |taken: bool| {
        if taken {
            th.frames.last_mut().expect("the frame of the operator").pc = pc.wrapping_add_signed(insn.d()) as u32;
        }
    };
    match op {
        None | Some(Op::SetIndex | Op::SetField | Op::SetGlobal) => {}
        Some(Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe) => {
            jump(L::truthy(&v).unwrap_or(false) != (insn.aux & CMP_NEGATE != 0));
        }
        Some(Op::ForGenPrep) => jump(true),
        Some(Op::Method) => {
            th.stack[base + insn.a() + 1] = th.stack[base + insn.b()].clone();
            th.stack[base + insn.a()] = v;
        }
        Some(_) => th.stack[base + insn.a()] = v,
    }
    Ok(())
}
