//! Threads in a saved state: a suspended [`Thread`] with its frames, handlers and values. What it had for
//! speed alone, such as inline caches and native code, comes back by itself.

use std::ptr::NonNull;

use lumen_common::image::wire::{Reader, Writer};

use super::image::{Decode, Encode};
use super::thread::{Frame, Thread};
use super::{Callee, Closure, Lang, Proto};
use crate::exec::Handler;

/// The closure that the function `f` runs, where values that are functions hold one.
pub fn closure_in<L: Lang>(f: &L::Value) -> Option<NonNull<Closure<L>>> {
    match L::callee(f) {
        Callee::Closure(c) => Some(NonNull::from(c)),
        _ => None,
    }
}

impl<L: Lang> Thread<L> {
    /// Write the thread, which is suspended. `closure` gives the closure of what is in the slot of a
    /// function ([`closure_in`]).
    pub fn save<C: Encode<L> + ?Sized>(
        &self,
        w: &mut Writer,
        codec: &mut C,
        closure: impl Fn(&L::Value) -> Option<NonNull<Closure<L>>>,
    ) -> Result<(), String> {
        #[cfg(feature = "jit")]
        let driver = self.jit.parked_yield;
        #[cfg(not(feature = "jit"))]
        let driver = false;
        if self.nest != 0 || self.aside.is_some() || driver {
            return Err("a thread that runs".into());
        }
        if self.suspended_in_debugger() {
            return Err("a thread that stands at a breakpoint".into());
        }
        let waits = self.resume.map_or(0, |(slot, _)| slot);
        let used = self.frames.iter().map(|f| f.extent as usize).fold(self.top.max(self.floor).max(waits), usize::max);
        w.usize(used);
        for v in &self.stack[..used.min(self.stack.len())] {
            codec.encode_value(w, v)?;
        }
        for _ in self.stack.len()..used {
            codec.encode_value(w, &L::Value::default())?;
        }
        w.usize(self.top);
        w.usize(self.floor);
        w.usize(self.frames.len());
        for f in self.frames.iter() {
            if closure(&self.stack[f.func as usize]).map(|c| c.as_ptr().cast_const()) != Some(f.closure) {
                return Err("a function that is not where it was called".into());
            }
            for n in [f.func, f.base, f.extent, f.pc, f.nvarargs, f.handlers, f.tails] {
                w.uv(n as u64);
            }
            w.iv(f.want as i64);
        }
        w.usize(self.handlers.len());
        for h in self.handlers.iter() {
            w.usize(h.catch_pc);
            w.usize(h.stack_depth);
        }
        for values in [&self.out, &self.extra] {
            w.usize(values.len());
            for v in values {
                codec.encode_value(w, v)?;
            }
        }
        w.bool(self.resume.is_some());
        if let Some((slot, want)) = self.resume {
            w.usize(slot);
            w.iv(want as i64);
        }
        w.usize(self.raised.len());
        for &(at, by) in &self.raised {
            w.uv(at as u64);
            w.uv(by as u64);
        }
        for flag in [self.finishing, self.yieldable, self.pausable, self.late] {
            w.bool(flag);
        }
        w.uv(self.max_depth as u64);
        Ok(())
    }
}

/// A thread that was read. Its frames only have a place once their functions are there.
pub struct Parked<L: Lang> {
    thread: Thread<L>,
    frames: Vec<Frame<L>>,
    handlers: Vec<Handler>,
}

impl<L: Lang> Parked<L> {
    /// Read what [`Thread::save`] wrote.
    pub fn read<C: Decode<L> + ?Sized>(r: &mut Reader<'_>, codec: &mut C) -> Result<Parked<L>, String> {
        let mut values = |r: &mut Reader<'_>| -> Result<Vec<L::Value>, String> {
            let n = r.count()?;
            let mut values = Vec::with_capacity(n);
            for _ in 0..n {
                values.push(codec.decode_value(r)?);
            }
            Ok(values)
        };
        let int = |r: &mut Reader<'_>| -> Result<i32, String> {
            i32::try_from(r.iv()?).map_err(|_| "a number out of range".to_owned())
        };
        let stack = values(r)?;
        let used = stack.len();
        let mut thread = Thread::from_buffers(stack, Vec::new());
        thread.top = r.usize()?;
        thread.floor = r.usize()?;
        let mut frames = Vec::new();
        for _ in 0..r.count()? {
            frames.push(Frame {
                closure: std::ptr::null(),
                func: r.u32()?,
                base: r.u32()?,
                extent: r.u32()?,
                pc: r.u32()?,
                nvarargs: r.u32()?,
                handlers: r.u32()?,
                tails: r.u32()?,
                want: int(r)?,
            });
        }
        let mut handlers = Vec::new();
        for _ in 0..r.count()? {
            handlers.push(Handler { catch_pc: r.usize()?, stack_depth: r.usize()? });
        }
        thread.out = values(r)?;
        thread.extra = values(r)?;
        thread.resume = if r.bool()? { Some((r.usize()?, int(r)?)) } else { None };
        for _ in 0..r.count()? {
            thread.raised.push((r.u32()?, r.u32()?));
        }
        thread.finishing = r.bool()?;
        thread.yieldable = r.bool()?;
        thread.pausable = r.bool()?;
        thread.late = r.bool()?;
        thread.set_max_depth(r.u32()?);
        let waits = thread.resume.map_or(0, |(slot, _)| slot);
        if thread.top > used || thread.floor > used || waits > used {
            return Err("a thread with too few values".into());
        }
        Ok(Parked { thread, frames, handlers })
    }

    /// The thread, now that what its values refer to is there. `closure` is as for [`Thread::save`].
    pub fn thread(self, closure: impl Fn(&L::Value) -> Option<NonNull<Closure<L>>>) -> Result<Thread<L>, String> {
        let Parked { mut thread, frames, handlers } = self;
        let used = thread.stack.len();
        let bad = || "a frame that does not fit its function".to_owned();
        // From the innermost frame outwards, so that each has the handlers which none further in has.
        let (mut end, mut owned) = (used, handlers.len());
        for (k, f) in frames.iter().enumerate().rev() {
            let (func, extent) = (f.func as usize, f.extent as usize);
            let raised = thread.raised.iter().filter(|r| r.0 as usize == k + 1).map(|r| r.1 as usize).sum();
            let base = (f.base as usize).checked_sub(raised).ok_or_else(bad)?;
            let c = thread.stack.get(func).and_then(&closure).ok_or("a frame without a function")?;
            // SAFETY: the value on the stack keeps the closure.
            let p: &Proto<L> = unsafe { &c.as_ref().proto };
            let pc = f.pc as usize;
            let fits = func < end && func < base && base + p.max_stack as usize == extent && extent <= used && p.is_start(pc);
            let mut own = handlers.get(f.handlers as usize..owned).ok_or_else(bad)?.iter();
            if !fits || own.any(|h| !p.is_start(h.catch_pc) || h.stack_depth > used) {
                return Err(bad());
            }
            (end, owned) = (func, f.handlers as usize);
        }
        if owned != 0 {
            return Err(bad());
        }
        for mut f in frames {
            f.closure = closure(&thread.stack[f.func as usize]).ok_or_else(bad)?.as_ptr();
            thread.frames.push(f);
        }
        for h in handlers {
            thread.handlers.push(h);
        }
        Ok(thread)
    }
}
