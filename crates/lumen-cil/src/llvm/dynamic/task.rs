//! Tasks and async state machines on the library's promises.
//!
//! A task, a value task and an awaiter are the promise itself. A builder or a
//! completion source is a map holding the promise and its resolving functions.
use super::calls::Fw;
use super::tx::{Rep, Tx};
use crate::types::TypeId;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Args, Arith, Compare, Const, FuncId, Narrow, Op};

pub(super) const PROMISE: &str = "p";
pub(super) const RESOLVE: &str = "y";
pub(super) const REJECT: &str = "n";
const ASYNC: &str = "System.Runtime.CompilerServices.";

impl<'g, 'r> Tx<'g, 'r> {
    pub fn call_key(&mut self, key: FuncId, args: &[usize], dst: Option<usize>) {
        let w = self.tmp(args.len() + 1);
        self.emit(Op::Closure { dst: w, function: key, captures: vec![] });
        for (i, a) in args.iter().enumerate() { self.copy(w + 1 + i, *a); }
        self.call_at(w, args.len(), dst.is_some());
        if let Some(d) = dst { self.copy(d, w); }
    }

    pub fn call_value(&mut self, f: usize, args: &[usize], dst: Option<usize>) {
        let w = self.tmp(args.len() + 1);
        self.copy(w, f);
        for (i, a) in args.iter().enumerate() { self.copy(w + 1 + i, *a); }
        self.call_at(w, args.len(), dst.is_some());
        if let Some(d) = dst { self.copy(d, w); }
    }

    pub(super) fn field_of(&mut self, dst: usize, table: usize, key: &str) {
        let k = self.tmp(1);
        self.constant(k, Const::text(key));
        self.emit(Op::GetIndex { dst, on: table, key: k });
    }

    /// A pending promise with the functions that settle it, in a map.
    pub fn task_source(&mut self, dst: usize) -> Result<(), String> {
        let executor = self.g.synth("$task.executor", 2, |tx| {
            tx.set_global("$task.resolve", 0);
            tx.set_global("$task.reject", 1);
            Ok(())
        })?;
        let (w, p, res, rej, m, k) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        self.emit(Op::Closure { dst: w, function: executor, captures: vec![] });
        self.library(p, I::PromiseNew, [w]);
        self.get_global(res, "$task.resolve");
        self.get_global(rej, "$task.reject");
        self.emit(Op::New { dst: m, kind: abi::MAP, items: vec![] });
        for (key, v) in [(PROMISE, p), (RESOLVE, res), (REJECT, rej)] {
            self.constant(k, Const::text(key));
            self.emit(Op::SetIndex { on: m, key: k, src: v });
        }
        self.copy(dst, m);
        Ok(())
    }

    /// `R(dst) = 1` when the promise in `R(src)` has settled, else 0.
    fn promise_done(&mut self, dst: usize, src: usize) {
        let (s, z) = (self.tmp(1), self.tmp(1));
        self.library(s, I::PromiseState, [src]);
        self.int32(z, 0);
        self.compare(dst, Compare::Ne, s, z);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
    }

    fn promise_state_is(&mut self, dst: usize, src: usize, state: i32) {
        let (s, z) = (self.tmp(1), self.tmp(1));
        self.library(s, I::PromiseState, [src]);
        self.int32(z, state);
        self.compare(dst, Compare::Eq, s, z);
        self.convert(dst, dst, abi::INT32, Narrow::Wrap);
    }

    fn state_machine_key(&mut self, machine: TypeId) -> Result<FuncId, String> {
        let iface = self.g.rt.ts.known_type("System.Runtime.CompilerServices.IAsyncStateMachine")?;
        let decl = self.g.rt.ts.method_named(iface, "MoveNext", 0).ok_or("IAsyncStateMachine.MoveNext is missing")?;
        let (target, _) = self.g.rt.ts.resolve_virtual(machine, decl)?;
        self.g.want(target)
    }

    /// `R(dst)` = a callable that runs `MoveNext` of the state machine in `R(machine)`.
    fn continuation(&mut self, dst: usize, key: FuncId, machine: usize) {
        let p = self.tmp(2);
        self.emit(Op::Closure { dst: p, function: key, captures: vec![] });
        self.copy(p + 1, machine);
        self.library(dst, I::Bind, [p, p + 1]);
    }

    pub(super) fn after(&mut self, dst: usize, promise: usize, cont: usize) {
        let p = self.tmp(3);
        self.copy(p, promise);
        self.copy(p + 1, cont);
        self.copy(p + 2, cont);
        self.library(dst, I::PromiseThen, [p, p + 1, p + 2]);
    }

    pub fn task_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (owner, name) = (fw.owner.as_str(), fw.name.as_str());
        let is_builder = owner.starts_with(ASYNC) && owner.contains("MethodBuilder");
        let is_awaiter = owner.starts_with(ASYNC) && (owner.contains("Awaiter") || owner.contains("Awaitable"));
        if is_builder {
            return self.builder_member(fw, a0, n);
        }
        if is_awaiter {
            return Ok(match name {
                "get_IsCompleted" => { self.promise_done(a0, a0); true }
                "GetResult" => {
                    self.library(a0, I::TaskWait, [a0]);
                    true
                }
                "GetAwaiter" => true,
                "OnCompleted" | "UnsafeOnCompleted" => {
                    let r = self.tmp(1);
                    self.after(r, a0, a0 + 1);
                    true
                }
                _ => false,
            });
        }
        match (owner, name) {
            ("System.Runtime.CompilerServices.AsyncHelpers", "Await" | "AwaitAwaiter" | "UnsafeAwaitAwaiter") => {
                if self.in_async_body() { self.emit(Op::Await { dst: a0, src: a0 }); } else { self.library(a0, I::TaskWait, [a0]); }
                Ok(true)
            }
            (o, _) if o.starts_with("System.Threading.Tasks.Sources.ManualResetValueTaskSourceCore") => self.core_member(fw, a0, n),
            ("System.Threading.Tasks.Task" | "System.Threading.Tasks.Task`1" | "System.Threading.Tasks.ValueTask" | "System.Threading.Tasks.ValueTask`1", _) => self.task_member(fw, a0, n),
            ("System.Threading.Tasks.TaskCompletionSource" | "System.Threading.Tasks.TaskCompletionSource`1", _) => self.source_member(fw, a0, n),
            ("System.Threading.Interlocked", _) => self.interlocked(fw, a0, n),
            ("System.Threading.Monitor", "Wait" | "Pulse" | "PulseAll" | "Enter" | "Exit") => {
                self.monitor_member(name, a0, n)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn builder_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let name = fw.name.as_str();
        match name {
            "Create" => self.task_source(a0)?,
            "SetStateMachine" => {}
            "get_Task" => self.field_of(a0, a0, PROMISE),
            "SetResult" => {
                let f = self.tmp(1);
                self.field_of(f, a0, RESOLVE);
                if n == 1 { self.constant(a0 + 1, Const::Nil); }
                self.call_value(f, &[a0 + 1], None);
            }
            "SetException" => {
                let f = self.tmp(1);
                self.field_of(f, a0, REJECT);
                self.call_value(f, &[a0 + 1], None);
            }
            "Complete" => {}
            "Start" | "MoveNext" => {
                let machine = *fw.targs.last().ok_or("Start without a state machine type")?;
                let key = self.state_machine_key(machine)?;
                if matches!(self.rep_of_type(machine)?, Rep::Ref) { self.deref(a0 + 1, a0 + 1); }
                self.call_key(key, &[a0 + 1], None);
            }
            "AwaitUnsafeOnCompleted" | "AwaitOnCompleted" => {
                let [.., awaiter, machine] = fw.targs.as_slice() else { return Ok(false) };
                let (awaiter, machine) = (*awaiter, *machine);
                let key = self.state_machine_key(machine)?;
                let cont = self.tmp(1);
                if matches!(self.rep_of_type(machine)?, Rep::Ref) { self.deref(a0 + 2, a0 + 2); }
                self.continuation(cont, key, a0 + 2);
                if matches!(self.rep_of_type(awaiter)?, Rep::Lib) {
                    let r = self.tmp(1);
                    self.after(r, a0 + 1, cont);
                } else {
                    let iface = self.g.rt.ts.known_type("System.Runtime.CompilerServices.INotifyCompletion")?;
                    let decl = self.g.rt.ts.method_named(iface, "OnCompleted", 1).ok_or("INotifyCompletion.OnCompleted is missing")?;
                    let (target, _) = self.g.rt.ts.resolve_virtual(awaiter, decl)?;
                    let key = self.g.want(target)?;
                    self.call_key(key, &[a0 + 1, cont], None);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn task_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let (name, ps) = (fw.name.as_str(), fw.params.iter().map(String::as_str).collect::<Vec<_>>());
        match (name, ps.as_slice()) {
            (".ctor", []) => {
                let r = self.tmp(1);
                self.constant(r, Const::Nil);
                self.library(r, I::PromiseResolve, [r]);
                self.store_through(a0, r);
            }
            (".ctor", [_, _]) => {
                let r = self.tmp(1);
                self.iterator_promise(r, a0 + 1);
                self.store_through(a0, r);
            }
            (".ctor", [_]) => {
                let r = self.tmp(1);
                self.library(r, I::PromiseResolve, [a0 + 1]);
                self.store_through(a0, r);
            }
            ("GetAwaiter" | "ConfigureAwait" | "AsTask", _) => {}
            ("get_IsCompleted", []) => self.promise_done(a0, a0),
            ("get_IsFaulted", []) => self.promise_state_is(a0, a0, 2),
            ("get_IsCanceled", []) => self.promise_status(a0, 0),
            ("get_Status", []) => self.promise_status(a0, 1),
            ("get_Exception", []) => self.promise_status(a0, 2),
            ("get_IsCompletedSuccessfully", []) => self.promise_state_is(a0, a0, 1),
            ("get_Result" | "Wait", []) => {
                let (exc, pad, end) = (self.tmp(1), self.label(), self.label());
                self.enter(pad, exc);
                self.library(a0, I::TaskWait, [a0]);
                self.leave();
                self.jump(end);
                self.bind(pad);
                let (agg, c, m) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.get_global(c, "System.AggregateException");
                self.emit(Op::NewObject { dst: agg, kind: abi::OBJECT, proto: c });
                self.constant(m, Const::text("One or more errors occurred."));
                self.set_field(agg, "message", m);
                self.set_field(agg, "inner", exc);
                self.emit(Op::Throw { value: agg, keeps_frames: false });
                self.bind(end);
            }
            ("FromResult", [_]) => self.library(a0, I::PromiseResolve, [a0]),
            ("FromException", [_]) => self.library(a0, I::PromiseReject, [a0]),
            ("get_CompletedTask", []) => {
                self.constant(a0, Const::Nil);
                self.library(a0, I::PromiseResolve, [a0]);
            }
            ("Delay", [first, rest @ ..]) => {
                if first.contains("TimeSpan") {
                    let k = self.real_field("System.TimeSpan", "_ticks");
                    self.get_field(a0, a0, &k);
                    self.binary(a0, Arith::Div, a0, Const::Int(10_000));
                    self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                }
                if rest.first().is_some_and(|t| t.contains("CancellationToken")) {
                    let key = self.delay_with_token()?;
                    self.call_key(key, &[a0, a0 + 1], Some(a0));
                } else {
                    self.library(a0, I::PromiseTimer, [a0]);
                }
            }
            ("Yield", []) => {
                let (p, noop) = (self.tmp(3), self.g.synth("$task.noop", 0, |_| Ok(()))?);
                self.constant(p, Const::Nil);
                self.library(p, I::PromiseResolve, [p]);
                self.emit(Op::Closure { dst: p + 1, function: noop, captures: vec![] });
                self.copy(p + 2, p + 1);
                self.library(a0, I::PromiseThen, [p, p + 1, p + 2]);
            }
            ("Run", [_]) => {
                let p = self.tmp(3);
                self.constant(p, Const::Nil);
                self.library(p, I::PromiseResolve, [p]);
                self.copy(p + 1, a0);
                self.constant(p + 2, Const::Nil);
                self.library(a0, I::PromiseThen, [p, p + 1, p + 2]);
            }
            ("WhenAny", ps) if !ps.is_empty() => {
                if ps.len() == 2 && n == 2 {
                    let (p, l) = (self.tmp(2), self.tmp(1));
                    self.copy(p, a0);
                    self.copy(p + 1, a0 + 1);
                    self.emit(Op::New { dst: l, kind: abi::LIST, items: vec![p, p + 1] });
                    self.copy(a0, l);
                } else if ps[0].contains("Span") {
                    let l = self.tmp(1);
                    self.span_to_list(l, a0);
                    self.copy(a0, l);
                }
                let key = self.g.synth("$task.whenany", 1, |tx| {
                    let (len, out, i, one, c, p, f, m) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1));
                    let (b, t, ident, top, end) = (tx.tmp(2), tx.tmp(3), tx.g.synth("$task.self", 2, |tx| {
                        tx.emit(Op::Return { values: Args::one(0) });
                        Ok(())
                    })?, tx.label(), tx.label());
                    tx.emit(Op::Length { dst: len, src: 0 });
                    tx.emit(Op::NewFilled { dst: out, count: len, fill: Const::Nil });
                    tx.int32(i, 0);
                    tx.int32(one, 1);
                    tx.bind(top);
                    tx.compare(c, Compare::Lt, i, len);
                    tx.branch(c, false, end);
                    tx.emit(Op::GetIndex { dst: p, on: 0, key: i });
                    tx.emit(Op::Closure { dst: b, function: ident, captures: vec![] });
                    tx.copy(b + 1, p);
                    tx.library(f, I::Bind, [b, b + 1]);
                    tx.copy(t, p);
                    tx.copy(t + 1, f);
                    tx.copy(t + 2, f);
                    tx.library(m, I::PromiseThen, [t, t + 1, t + 2]);
                    tx.emit(Op::SetIndex { on: out, key: i, src: m });
                    tx.binary(i, Arith::Add, i, one);
                    tx.jump(top);
                    tx.bind(end);
                    let r = tx.tmp(1);
                    tx.library(r, I::PromiseRace, [out]);
                    tx.emit(Op::Return { values: Args::one(r) });
                    Ok(())
                })?;
                self.call_key(key, &[a0], Some(a0));
            }
            ("FromCanceled", _) => {
                let (c, e) = (self.tmp(1), self.tmp(1));
                self.canceled_exception(e, c);
                self.library(a0, I::PromiseReject, [e]);
            }
            ("WhenAll", [p]) => {
                if p.contains("Span") { let l = self.tmp(1); self.span_to_list(l, a0); self.copy(a0, l); }
                self.library(a0, I::PromiseAll, [a0])
            }
            ("ContinueWith", [_] | [_, _]) => {
                let key = self.g.synth("$task.continue", 2, |tx| {
                    let (f, t, r) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
                    let k = tx.tmp(1);
                    tx.int32(k, 0);
                    tx.emit(Op::GetIndex { dst: f, on: 0, key: k });
                    tx.int32(k, 1);
                    tx.emit(Op::GetIndex { dst: t, on: 0, key: k });
                    tx.call_value(f, &[t], Some(r));
                    tx.emit(Op::Return { values: Args::one(r) });
                    Ok(())
                })?;
                let (pair, list, b, cont, p) = (self.tmp(2), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(3));
                self.copy(pair, a0 + 1);
                self.copy(pair + 1, a0);
                self.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
                self.emit(Op::Closure { dst: b, function: key, captures: vec![] });
                self.copy(b + 1, list);
                self.library(cont, I::Bind, [b, b + 1]);
                self.copy(p, a0);
                self.copy(p + 1, cont);
                self.copy(p + 2, cont);
                self.library(a0, I::PromiseThen, [p, p + 1, p + 2]);
            }
            _ => { let _ = n; return Ok(false) }
        }
        Ok(true)
    }

    fn source_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        match fw.name.as_str() {
            ".ctor" => self.task_source(a0)?,
            "get_Task" => self.field_of(a0, a0, PROMISE),
            "SetResult" | "TrySetResult" => {
                let f = self.tmp(1);
                self.field_of(f, a0, RESOLVE);
                if n == 1 { self.constant(a0 + 1, Const::Nil); }
                self.call_value(f, &[a0 + 1], None);
                if fw.name == "TrySetResult" { self.int32(a0, 1); }
            }
            "SetCanceled" | "TrySetCanceled" => {
                let (f, e, c) = (self.tmp(1), self.tmp(1), self.tmp(1));
                self.canceled_exception(e, c);
                self.field_of(f, a0, REJECT);
                self.call_value(f, &[e], None);
                if fw.name == "TrySetCanceled" { self.int32(a0, 1); }
            }
            "SetException" | "TrySetException" => {
                let f = self.tmp(1);
                self.field_of(f, a0, REJECT);
                self.call_value(f, &[a0 + 1], None);
                if fw.name == "TrySetException" { self.int32(a0, 1); }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn interlocked(&mut self, fw: &Fw, a0: usize, _n: usize) -> Result<bool, String> {
        let wide = matches!(fw.ret, Some(Rep::I8));
        let one = |tx: &mut Self, delta: i32| {
            let (v, k) = (tx.tmp(1), tx.tmp(1));
            tx.deref(v, a0);
            tx.constant(k, if wide { Const::Int(i64::from(delta)) } else { Const::Int32(delta) });
            tx.binary(v, Arith::Add, v, k);
            tx.store_through(a0, v);
            tx.copy(a0, v);
        };
        match fw.name.as_str() {
            "Increment" => one(self, 1),
            "Decrement" => one(self, -1),
            "Add" => {
                let v = self.tmp(1);
                self.deref(v, a0);
                self.binary(v, Arith::Add, v, a0 + 1);
                self.store_through(a0, v);
                self.copy(a0, v);
            }
            "Exchange" => {
                let v = self.tmp(1);
                self.deref(v, a0);
                self.store_through(a0, a0 + 1);
                self.copy(a0, v);
            }
            "CompareExchange" => {
                let (v, c, skip) = (self.tmp(1), self.tmp(1), self.label());
                self.deref(v, a0);
                self.compare(c, Compare::Eq, v, a0 + 2);
                self.branch(c, false, skip);
                self.store_through(a0, a0 + 1);
                self.bind(skip);
                self.copy(a0, v);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = a new `TaskCanceledException`; `class` is a scratch register.
    pub(super) fn canceled_exception(&mut self, dst: usize, class: usize) {
        let m = self.tmp(1);
        self.get_global(class, "System.Threading.Tasks.TaskCanceledException");
        self.emit(Op::NewObject { dst, kind: abi::OBJECT, proto: class });
        self.constant(m, Const::text("A task was canceled."));
        self.set_field(dst, "message", m);
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(a0)` = `IsCanceled` (0), `Status` (1) or `Exception` (2) of the promise in `R(a0)`.
    fn promise_status(&mut self, a0: usize, what: u32) {
        let (state, reason, c, flag, k, end, rejected, canceled) =
            (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        self.library(state, I::PromiseState, [a0]);
        self.library(reason, I::PromiseReason, [a0]);
        self.int32(k, 2);
        self.compare(c, Compare::Eq, state, k);
        self.branch(c, true, rejected);
        match what {
            0 => self.int32(a0, 0),
            1 => {
                self.int32(k, 0);
                self.compare(c, Compare::Eq, state, k);
                self.convert(c, c, abi::INT32, Narrow::Wrap);
                self.int32(a0, 5);
                let pending = self.label();
                self.branch(c, true, pending);
                self.jump(end);
                self.bind(pending);
                self.int32(a0, 1);
            }
            _ => self.constant(a0, Const::Nil),
        }
        self.jump(end);
        self.bind(rejected);
        self.get_global(c, "System.OperationCanceledException");
        self.emit(Op::InstanceOf { dst: flag, src: reason, class: c });
        self.branch(flag, true, canceled);
        match what {
            0 => self.int32(a0, 0),
            1 => self.int32(a0, 7),
            _ => {
                let (agg, m) = (self.tmp(1), self.tmp(1));
                self.get_global(c, "System.AggregateException");
                self.emit(Op::NewObject { dst: agg, kind: abi::OBJECT, proto: c });
                self.constant(m, Const::text("One or more errors occurred."));
                self.set_field(agg, "message", m);
                self.set_field(agg, "inner", reason);
                self.copy(a0, agg);
            }
        }
        self.jump(end);
        self.bind(canceled);
        match what {
            0 => self.int32(a0, 1),
            1 => self.int32(a0, 6),
            _ => self.constant(a0, Const::Nil),
        }
        self.bind(end);
    }
}

const CORE_SOURCE: &str = "_continuation";
const ITERATOR_CORE: &str = "<>v__promiseOfValueOrEnd";

impl<'g, 'r> Tx<'g, 'r> {
    /// `ManualResetValueTaskSourceCore<T>`: the struct keeps a completion source map, replaced by `Reset`.
    pub(super) fn core_member(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let source = |tx: &mut Self, dst: usize| tx.get_field(dst, a0, CORE_SOURCE);
        match fw.name.as_str() {
            "Reset" => {
                let m = self.tmp(1);
                self.task_source(m)?;
                self.set_field(a0, CORE_SOURCE, m);
            }
            "get_Version" => self.int32(a0, 0),
            "get_RunContinuationsAsynchronously" => self.int32(a0, 0),
            "set_RunContinuationsAsynchronously" => {}
            "SetResult" | "SetException" => {
                let (m, f) = (self.tmp(1), self.tmp(1));
                source(self, m);
                self.field_of(f, m, if fw.name == "SetResult" { RESOLVE } else { REJECT });
                if n == 1 { self.constant(a0 + 1, Const::Nil); }
                self.call_value(f, &[a0 + 1], None);
            }
            "GetResult" => {
                let m = self.tmp(1);
                source(self, m);
                self.field_of(a0, m, PROMISE);
                self.library(a0, I::TaskWait, [a0]);
            }
            "GetStatus" => {
                let m = self.tmp(1);
                source(self, m);
                self.field_of(m, m, PROMISE);
                self.library(a0, I::PromiseState, [m]);
            }
            "OnCompleted" => {
                let key = self.g.synth("$vts.continue", 2, |tx| {
                    let (f, s, k) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
                    tx.int32(k, 0);
                    tx.emit(Op::GetIndex { dst: f, on: 0, key: k });
                    tx.int32(k, 1);
                    tx.emit(Op::GetIndex { dst: s, on: 0, key: k });
                    tx.call_value(f, &[s], None);
                    tx.emit(Op::Return { values: Args::none() });
                    Ok(())
                })?;
                let (m, pair, list, b, cont, r) = (self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1));
                source(self, m);
                self.field_of(m, m, PROMISE);
                self.copy(pair, a0 + 1);
                self.copy(pair + 1, a0 + 2);
                self.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
                self.emit(Op::Closure { dst: b, function: key, captures: vec![] });
                self.copy(b + 1, list);
                self.library(cont, I::Bind, [b, b + 1]);
                self.after(r, m, cont);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The promise of the compiler-generated async iterator behind an `IValueTaskSource`.
    fn iterator_promise(&mut self, dst: usize, iterator: usize) {
        let core = self.tmp(1);
        self.get_field(core, iterator, ITERATOR_CORE);
        self.get_field(core, core, CORE_SOURCE);
        self.field_of(dst, core, PROMISE);
    }
}
