//! JS on the shared register loop and JIT of `lumen_vm::bytecode` (feature `shared-loop`,
//! selected with `LUMEN_JS_LOOP=shared`; the JS interpreter of this module's parent stays the
//! default). See `docs/lumen-vm.md` ("JS on the shared loop").
//!
//! A compiled [`Chunk`] is translated to a shared prototype on its first run ([`closure`]); a
//! chunk that does not translate keeps running on the JS interpreter. Calls between JS
//! functions go through the engine's call path (`Interp::call`), which enters the callee's
//! prototype on a thread of its own ([`run_frame`]).

mod ext;
mod lang;
mod translate;

use std::rc::Rc;

use lumen_vm::bytecode::{call_closure, Closure};

pub(crate) use lang::JsLang;
use lang::JsThread;

use super::Chunk;
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::Value;

/// Whether JS runs on the shared loop (`LUMEN_JS_LOOP=shared`; `legacy` or unset: the JS
/// interpreter).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LUMEN_JS_LOOP").is_ok_and(|v| v == "shared"))
}

fn log_bails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JS_LOOP_LOG").is_some())
}

/// A JS frame running on the shared loop: what its extension ops need besides registers.
pub(crate) struct Frame {
    chunk: *const Chunk,
    env: Env,
}

/// The interpreter's shared-loop state.
#[derive(Default)]
pub(crate) struct State {
    /// Idle threads (one per nested run).
    threads: Vec<JsThread>,
    frames: Vec<Frame>,
    /// A non-throw completion travelling as the uncatchable `Empty` (see `JsLang::abrupt`).
    abrupt: Option<Abrupt>,
    /// The operand buffer of generic ops.
    scratch: Vec<Value>,
}

/// The chunk's shared-loop function, translating it on first use.
#[inline]
pub(crate) fn closure(chunk: &Chunk) -> Option<&Closure<JsLang>> {
    chunk.shared.get_or_init(|| make(chunk)).as_deref()
}

#[cold]
#[inline(never)]
fn make(chunk: &Chunk) -> Option<Box<Closure<JsLang>>> {
    match translate::translate(chunk) {
        Ok(p) => Some(Box::new(Closure {
            proto: Rc::new(p),
            upvals: Box::new([]),
        })),
        Err(why) => {
            if log_bails() {
                eprintln!("[js-loop] bail {}: {why}", chunk.debug_name);
            }
            None
        }
    }
}

/// Run `chunk`'s function `c` with its slots already seeded (`slots`, drained) and `this`
/// bound, in run environment `env`.
#[inline(never)]
pub(crate) fn run_frame(
    i: &mut Interp,
    chunk: &Chunk,
    c: &Closure<JsLang>,
    env: &Env,
    slots: &mut Vec<Value>,
    this_val: Value,
) -> Result<Value, Abrupt> {
    let mut th = i.vm_shared.threads.pop().unwrap_or_default();
    i.vm_shared.frames.push(Frame {
        chunk: chunk as *const Chunk,
        env: env.clone(),
    });
    let args = slots.drain(..).chain(std::iter::once(this_val));
    let lang = JsLang::of(i);
    // SAFETY: the chunk owns `c` and outlives this call.
    let r = unsafe { call_closure(lang, &mut th, c, ExactLen(args, chunk.n_slots + 1)) };
    let out = match r {
        Ok(rets) => {
            let v = th.rets(rets).first().cloned().unwrap_or_default();
            th.pop_rets(rets);
            Ok(v)
        }
        Err(Value::Empty) => Err(i
            .vm_shared
            .abrupt
            .take()
            .unwrap_or_else(|| Abrupt::Throw(Value::Undefined))),
        Err(e) => Err(Abrupt::Throw(e)),
    };
    i.vm_shared.frames.pop();
    i.vm_shared.threads.push(th);
    out
}

/// An iterator of a known length.
struct ExactLen<I>(I, usize);

impl<I: Iterator> Iterator for ExactLen<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        self.0.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.1, Some(self.1))
    }
}

impl<I: Iterator> ExactSizeIterator for ExactLen<I> {}
