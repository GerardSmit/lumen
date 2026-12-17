//! Runtime services that are inert or trivial on the single-threaded cooperative scheduler:
//! cancellation, semaphores, events, threads that run when they are joined, thread locals.
use super::calls::Fw;
use super::task::{PROMISE, REJECT, RESOLVE};
use super::tx::{Rep, Tx, K};
use cildec::OpCode;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Args, Arith, Compare, Const, FuncId, Narrow, Op};

const CANCELED: &str = "canceled";
const CALLBACKS: &str = "cbs";
const COUNT: &str = "count";
const WAITERS: &str = "waiters";
const FLAG: &str = "flag";
const ENTRY: &str = "fn";
const STARTED: &str = "started";
const DONE: &str = "done";
const VALUES: &str = "values";
const FACTORY: &str = "factory";
const VALUE: &str = "v";

impl<'g, 'r> Tx<'g, 'r> {
    fn new_table(&mut self, dst: usize, kind: u32) {
        self.emit(Op::New { dst, kind, items: vec![] });
    }

    fn flag_of(&mut self, dst: usize, object: usize, name: &str) {
        self.get_field(dst, object, name);
    }

    fn set_int(&mut self, object: usize, name: &str, value: i32) {
        let t = self.tmp(1);
        self.int32(t, value);
        self.set_field(object, name, t);
    }

    /// The id of the running thread: 1 for the main one.
    fn current_thread(&mut self, dst: usize) {
        let ok = self.label();
        self.get_global_or_nil(dst, "$thread.id");
        self.branch_nil(dst, false, ok);
        self.int32(dst, 1);
        self.bind(ok);
    }

    fn cancel_function(&mut self) -> Result<FuncId, String> {
        self.g.synth("$cts.cancel", 1, |tx| {
            let (c, l, n, i, f, one, end, top, done) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label(), tx.label());
            tx.flag_of(c, 0, CANCELED);
            tx.branch(c, true, end);
            tx.set_int(0, CANCELED, 1);
            tx.get_field(l, 0, CALLBACKS);
            tx.emit(Op::Length { dst: n, src: l });
            tx.int32(i, 0);
            tx.int32(one, 1);
            tx.bind(top);
            tx.compare(c, Compare::Lt, i, n);
            tx.branch(c, false, done);
            tx.emit(Op::GetIndex { dst: f, on: l, key: i });
            tx.invoke_delegate(f, 1, false);
            tx.binary(i, Arith::Add, i, one);
            tx.jump(top);
            tx.bind(done);
            tx.bind(end);
            Ok(())
        })
    }

    pub fn sync_new(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let o = self.tmp(1);
        match fw.owner.as_str() {
            "System.Threading.CancellationTokenSource" => {
                let l = self.tmp(1);
                self.new_table(o, abi::OBJECT);
                self.set_int(o, CANCELED, 0);
                self.new_table(l, abi::LIST);
                self.set_field(o, CALLBACKS, l);
            }
            "System.Threading.SemaphoreSlim" => {
                let l = self.tmp(1);
                self.new_table(o, abi::OBJECT);
                if n >= 1 { self.set_field(o, COUNT, a0); } else { self.set_int(o, COUNT, 0); }
                self.new_table(l, abi::LIST);
                self.set_field(o, WAITERS, l);
            }
            "System.Threading.ManualResetEventSlim" => {
                self.new_table(o, abi::OBJECT);
                if n >= 1 {
                    let f = self.tmp(1);
                    self.convert(f, a0, abi::INT32, Narrow::Wrap);
                    self.set_field(o, FLAG, f);
                } else {
                    self.set_int(o, FLAG, 0);
                }
            }
            "System.Threading.Thread" => {
                self.g.threads = true;
                let f = self.tmp(1);
                self.copy(f, a0);
                self.new_table(o, abi::OBJECT);
                self.set_field(o, ENTRY, f);
                self.set_int(o, STARTED, 0);
                self.set_int(o, DONE, 0);
                self.set_int(o, "background", 0);
                let arg = self.tmp(1);
                self.constant(arg, Const::Nil);
                self.set_field(o, VALUE, arg);
            }
            "System.Threading.ThreadLocal`1" => {
                let (f, m) = (self.tmp(1), self.tmp(1));
                if n >= 1 && fw.params[0].contains("Func") { self.copy(f, a0); } else { self.constant(f, Const::Nil); }
                self.new_table(o, abi::OBJECT);
                self.set_field(o, FACTORY, f);
                self.new_table(m, abi::MAP);
                self.set_field(o, VALUES, m);
            }
            "System.Random" => {
                self.random_new(o, if n >= 1 { Some(a0) } else { None });
            }
            "System.Threading.AsyncLocal`1" => {
                self.new_table(o, abi::OBJECT);
                let v = self.tmp(1);
                self.constant(v, Const::Nil);
                self.set_field(o, VALUE, v);
            }
            _ => return Ok(false),
        }
        self.copy(a0, o);
        Ok(true)
    }

    /// `R(a0)` = the object of a token or source, or nil when the token is the default one.
    fn token_flag(&mut self, a0: usize) {
        let (nil, end) = (self.label(), self.label());
        self.branch_nil(a0, true, nil);
        self.flag_of(a0, a0, CANCELED);
        self.jump(end);
        self.bind(nil);
        self.int32(a0, 0);
        self.bind(end);
    }

    pub fn sync_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        let ps: Vec<&str> = fw.params.iter().map(String::as_str).collect();
        match (fw.owner.as_str(), fw.name.as_str(), ps.as_slice()) {
            ("System.GC", "Collect" | "KeepAlive" | "SuppressFinalize" | "ReRegisterForFinalize" | "WaitForPendingFinalizers" | "AddMemoryPressure" | "RemoveMemoryPressure", _) => {}
            ("System.GC", "get_MaxGeneration", _) => self.int32(a0, 2),
            ("System.GC", "CollectionCount" | "GetGeneration", _) => self.int32(a0, 0),
            ("System.GC", "GetTotalMemory", _) => self.constant(a0, Const::Int(0)),
            ("System.Runtime.InteropServices.GCHandle", "Alloc", _) => {
                let (o, v) = (self.tmp(1), self.tmp(1));
                self.copy(v, a0);
                self.new_table(o, abi::OBJECT);
                self.set_field(o, VALUE, v);
                self.copy(a0, o);
            }
            ("System.Runtime.InteropServices.GCHandle", "get_Target", []) => self.get_field(a0, a0, VALUE),
            ("System.Runtime.InteropServices.GCHandle", "set_Target", _) => self.set_field(a0, VALUE, a0 + 1),
            ("System.Runtime.InteropServices.GCHandle", "Free", []) => {}
            ("System.Runtime.InteropServices.GCHandle", "get_IsAllocated", []) => {
                let (nil, end) = (self.label(), self.label());
                self.branch_nil(a0, true, nil);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(nil);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("System.Threading.Volatile", "Read", _) => self.deref(a0, a0),
            ("System.Threading.Volatile", "Write", _) if n == 2 => self.store_through(a0, a0 + 1),
            ("System.Threading.Thread", "MemoryBarrier", _) => {}
            ("System.Threading.Thread", "Sleep", _) => {
                if ps.first().is_some_and(|p| p.contains("TimeSpan")) {
                    let k = self.real_field("System.TimeSpan", "_ticks");
                    self.get_field(a0, a0, &k);
                    self.binary(a0, Arith::Div, a0, Const::Int(10_000));
                    self.convert(a0, a0, abi::INT32, Narrow::Wrap);
                }
                self.thread_sleep_for(a0)?;
            }
            ("System.Threading.Thread", "Yield" | "SpinWait", _) => self.thread_pause()?,
            ("System.Threading.SpinWait", "SpinOnce" | "Reset", _) => {}

            ("System.Threading.CancellationTokenSource", "get_Token", []) => {}
            ("System.Threading.CancellationTokenSource" | "System.Threading.CancellationToken", "get_IsCancellationRequested", []) => self.token_flag(a0),
            ("System.Threading.CancellationToken", "get_CanBeCanceled", []) => {
                let (nil, end) = (self.label(), self.label());
                self.branch_nil(a0, true, nil);
                self.int32(a0, 1);
                self.jump(end);
                self.bind(nil);
                self.int32(a0, 0);
                self.bind(end);
            }
            ("System.Threading.CancellationToken", "get_None", []) => self.constant(a0, Const::Nil),
            ("System.Threading.CancellationTokenSource" | "System.Threading.CancellationToken", "ThrowIfCancellationRequested", []) => {
                let ok = self.label();
                self.token_flag(a0);
                self.branch(a0, false, ok);
                self.throw_new("System.OperationCanceledException", "The operation was canceled.");
                self.bind(ok);
            }
            ("System.Threading.CancellationTokenSource", "Cancel", _) => {
                let key = self.cancel_function()?;
                self.call_key(key, &[a0], None);
            }
            ("System.Threading.CancellationTokenSource", "CancelAfter", ["i4"]) => {
                let (t, p) = (self.tmp(1), self.tmp(3));
                self.library(t, I::PromiseTimer, [a0 + 1]);
                self.cancel_callback(p + 1, a0)?;
                self.copy(p, t);
                self.copy(p + 2, p + 1);
                self.library(t, I::PromiseThen, [p, p + 1, p + 2]);
            }
            ("System.Threading.CancellationTokenSource", "CreateLinkedTokenSource", _) if n <= 2 && !ps.first().is_some_and(|p| p.contains("[]")) => {
                let linked = self.tmp(1);
                self.new_table(linked, abi::OBJECT);
                self.set_int(linked, CANCELED, 0);
                let l = self.tmp(1);
                self.new_table(l, abi::LIST);
                self.set_field(linked, CALLBACKS, l);
                let toks: Vec<usize> = (0..n).map(|i| a0 + i).collect();
                for tok in toks {
                    let (end, pending, flag, cb, pair) = (self.label(), self.label(), self.tmp(1), self.tmp(1), self.tmp(2));
                    self.branch_nil(tok, true, end);
                    self.flag_of(flag, tok, CANCELED);
                    self.branch(flag, false, pending);
                    let key = self.cancel_function()?;
                    self.call_key(key, &[linked], None);
                    self.jump(end);
                    self.bind(pending);
                    self.cancel_callback(cb, linked)?;
                    self.get_field(pair, tok, CALLBACKS);
                    self.copy(pair + 1, cb);
                    self.library(flag, I::ListPush, [pair, pair + 1]);
                    self.bind(end);
                }
                self.copy(a0, linked);
            }
            ("System.Threading.CancellationTokenSource", "Dispose", _) => {}
            ("System.Threading.CancellationToken", "Register", [p]) | ("System.Threading.CancellationToken", "Register", [p, "bool" | "object"]) if p.contains("Action") => {
                let (flag, l, end, pending) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                if ps.len() == 2 && ps[1] == "object" {
                    let b = self.tmp(2);
                    self.copy(b, a0 + 1);
                    self.copy(b + 1, a0 + 2);
                    self.library(a0 + 1, I::Bind, [b, b + 1]);
                }
                self.branch_nil(a0, true, end);
                self.flag_of(flag, a0, CANCELED);
                self.branch(flag, false, pending);
                self.invoke_delegate(a0 + 1, 1, false);
                self.jump(end);
                self.bind(pending);
                let pair = self.tmp(2);
                self.get_field(l, a0, CALLBACKS);
                self.copy(pair, l);
                self.copy(pair + 1, a0 + 1);
                self.library(flag, I::ListPush, [pair, pair + 1]);
                self.bind(end);
            }
            ("System.Threading.CancellationTokenRegistration", _, _) => {}

            ("System.Threading.SemaphoreSlim", "get_CurrentCount", []) => self.get_field(a0, a0, COUNT),
            ("System.Threading.SemaphoreSlim", "Wait", _) => {
                let (c, z, ok, end) = (self.tmp(1), self.tmp(1), self.label(), self.label());
                let (this, pred) = (self.tmp(1), self.available_predicate()?);
                self.copy(this, a0);
                self.block_until(pred, this)?;
                self.copy(a0, this);
                self.get_field(c, a0, COUNT);
                self.int32(z, 0);
                self.compare(z, Compare::Gt, c, z);
                self.branch(z, true, ok);
                self.int32(a0, 0);
                self.jump(end);
                self.bind(ok);
                self.binary(c, Arith::Sub, c, Const::Int32(1));
                self.set_field(a0, COUNT, c);
                self.int32(a0, 1);
                self.bind(end);
            }
            ("System.Threading.SemaphoreSlim", "WaitAsync", _) => {
                let (c, z, imm, end, src, l) = (self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1), self.tmp(1));
                self.get_field(c, a0, COUNT);
                self.int32(z, 0);
                self.compare(z, Compare::Gt, c, z);
                self.branch(z, true, imm);
                self.task_source(src)?;
                self.get_field(l, a0, WAITERS);
                let pair = self.tmp(2);
                self.copy(pair, l);
                self.copy(pair + 1, src);
                self.library(z, I::ListPush, [pair, pair + 1]);
                self.constant(z, Const::text(PROMISE));
                self.emit(Op::GetIndex { dst: a0, on: src, key: z });
                self.jump(end);
                self.bind(imm);
                self.binary(c, Arith::Sub, c, Const::Int32(1));
                self.set_field(a0, COUNT, c);
                self.constant(a0, Const::Nil);
                self.library(a0, I::PromiseResolve, [a0]);
                self.bind(end);
            }
            ("System.Threading.SemaphoreSlim", "Release", _) => {
                let (l, c, n0, w, f, nil, end, this) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.tmp(1));
                self.copy(this, a0);
                let wake = self.label();
                self.get_field(c, a0, COUNT);
                self.get_field(l, a0, WAITERS);
                self.emit(Op::Length { dst: n0, src: l });
                self.int32(nil, 0);
                self.compare(nil, Compare::Gt, n0, nil);
                self.branch(nil, true, wake);
                self.copy(a0, c);
                self.binary(c, Arith::Add, c, Const::Int32(1));
                self.set_field(this, COUNT, c);
                self.jump(end);
                self.bind(wake);
                self.library(w, I::ListShift, [l]);
                self.constant(f, Const::text(RESOLVE));
                self.emit(Op::GetIndex { dst: f, on: w, key: f });
                self.constant(nil, Const::Nil);
                self.call_value(f, &[nil], None);
                self.copy(a0, c);
                self.bind(end);
            }

            ("System.Threading.ManualResetEventSlim", "Set", []) => self.set_int(a0, FLAG, 1),
            ("System.Threading.ManualResetEventSlim", "Reset", []) => self.set_int(a0, FLAG, 0),
            ("System.Threading.ManualResetEventSlim", "get_IsSet", []) => self.get_field(a0, a0, FLAG),
            ("System.Threading.ManualResetEventSlim", "Wait", _) => {
                let (this, f, ok) = (self.tmp(1), self.tmp(1), self.label());
                self.copy(this, a0);
                self.get_field(f, this, FLAG);
                self.branch(f, true, ok);
                let pred = self.field_predicate("$event.set", FLAG)?;
                self.block_until(pred, this)?;
                self.bind(ok);
                self.get_field(a0, this, FLAG);
            }
            ("System.Threading.ManualResetEventSlim", "Dispose", _) => {}

            ("System.Threading.Thread", "Start", _) => {
                if n == 2 { self.set_field(a0, VALUE, a0 + 1); }
                self.set_int(a0, STARTED, 1);
                self.thread_start(a0)?;
            }
            ("System.Threading.Thread", "Join", _) => {
                let (this, pred) = (self.tmp(1), self.field_predicate("$thread.done", DONE)?);
                self.copy(this, a0);
                self.block_until(pred, this)?;
                if n >= 2 { self.get_field(a0, this, DONE); }
            }
            ("System.Threading.Thread", "get_IsAlive", []) => {
                let (s, d, ok) = (self.tmp(1), self.tmp(1), self.label());
                self.get_field(s, a0, STARTED);
                self.get_field(d, a0, DONE);
                self.int32(a0, 0);
                self.branch(s, false, ok);
                self.branch(d, true, ok);
                self.int32(a0, 1);
                self.bind(ok);
            }
            ("System.Threading.Thread", "get_CurrentThread", []) => {
                self.new_table(a0, abi::OBJECT);
                self.set_int(a0, "background", 0);
                self.set_int(a0, STARTED, 1);
                self.set_int(a0, DONE, 0);
            }
            ("System.Threading.Thread", "get_IsBackground", []) => self.get_field(a0, a0, "background"),
            ("System.Threading.Thread", "set_IsBackground", _) => self.set_field(a0, "background", a0 + 1),
            ("System.Threading.Thread", "get_ManagedThreadId", []) => self.current_thread(a0),
            ("System.Threading.Thread", "get_Name", []) => {
                let p = self.tmp(2);
                self.copy(p, a0);
                self.constant(p + 1, Const::text("name"));
                self.library(a0, I::RawGet, [p, p + 1]);
            }
            ("System.Threading.Thread", "set_Name", _) => self.set_field(a0, "name", a0 + 1),

            ("System.Threading.ThreadLocal`1", "get_Value", []) => {
                let (m, id, has, end, v) = (self.tmp(1), self.tmp(1), self.tmp(2), self.label(), self.tmp(1));
                self.get_field(m, a0, VALUES);
                self.current_thread(id);
                self.copy(has, m);
                self.copy(has + 1, id);
                self.library(has, I::MapHas, [has, has + 1]);
                let missing = self.label();
                self.branch(has, false, missing);
                self.emit(Op::GetIndex { dst: a0, on: m, key: id });
                self.jump(end);
                self.bind(missing);
                let (f, none) = (self.tmp(1), self.label());
                self.get_field(f, a0, FACTORY);
                self.constant(v, Const::Nil);
                self.branch_nil(f, true, none);
                self.invoke_delegate_value(f, v);
                self.bind(none);
                self.emit(Op::SetIndex { on: m, key: id, src: v });
                self.copy(a0, v);
                self.bind(end);
            }
            ("System.Threading.ThreadLocal`1", "set_Value", _) => {
                let (m, id) = (self.tmp(1), self.tmp(1));
                self.get_field(m, a0, VALUES);
                self.current_thread(id);
                self.emit(Op::SetIndex { on: m, key: id, src: a0 + 1 });
            }
            ("System.Threading.AsyncLocal`1", "get_Value", []) => self.get_field(a0, a0, VALUE),
            ("System.Threading.AsyncLocal`1", "set_Value", _) => self.set_field(a0, VALUE, a0 + 1),
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `R(dst)` = the result of calling the nullary delegate in `R(f)`.
    fn invoke_delegate_value(&mut self, f: usize, dst: usize) {
        let w = self.tmp(1);
        self.copy(w, f);
        self.invoke_delegate(w, 1, true);
        self.copy(dst, w);
    }
}

const GENERATOR: &str = "s";

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = a `System.Random`, seeded from `R(seed)` or from the host clock.
    fn random_new(&mut self, dst: usize, seed: Option<usize>) {
        let (o, s, clock) = (self.tmp(1), self.tmp(1), self.tmp(1));
        match seed {
            Some(r) => self.copy(clock, r),
            None => {
                let (c, ok) = (self.tmp(1), self.label());
                self.library(clock, I::ClockWall, []);
                self.convert(clock, clock, abi::INT, Narrow::Wrap);
                self.get_global_or_nil(c, "$random.count");
                self.branch_nil(c, false, ok);
                self.int32(c, 0);
                self.bind(ok);
                self.binary(c, Arith::Add, c, Const::Int32(1));
                self.set_global("$random.count", c);
                self.binary(clock, Arith::Add, clock, c);
            }
        }
        self.library(s, I::SubtractiveSeed, [clock]);
        self.new_table(o, abi::OBJECT);
        self.set_field(o, GENERATOR, s);
        self.copy(dst, o);
    }

    pub fn random_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if fw.owner != "System.Random" { return Ok(false); }
        match fw.name.as_str() {
            ".ctor" if fw.has_this => return Ok(false),
            "Next" | "NextDouble" => {
                let p = self.tmp(n.max(1));
                self.get_field(p, a0, GENERATOR);
                for i in 1..n { self.copy(p + i, a0 + i); }
                let id = if fw.name == "Next" { I::SubtractiveNext } else { I::SubtractiveDouble };
                self.library(a0, id, run(p, n));
            }
            "get_Shared" => {
                let ok = self.label();
                self.get_global_or_nil(a0, "$random.shared");
                self.branch_nil(a0, false, ok);
                self.random_new(a0, None);
                self.set_global("$random.shared", a0);
                self.bind(ok);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// Throws `ArgumentOutOfRangeException` unless `Substring` of the text in `R(a0)` with the arguments
    /// after it stays inside the text.
    pub fn check_substring(&mut self, a0: usize, n: usize) {
        let (len, zero, c, bad, ok, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.tmp(1));
        self.emit(Op::Length { dst: len, src: a0 });
        self.int32(zero, 0);
        self.compare(c, Compare::Lt, a0 + 1, zero);
        self.branch(c, true, bad);
        if n == 3 {
            self.compare(c, Compare::Lt, a0 + 2, zero);
            self.branch(c, true, bad);
            self.binary(end, Arith::Add, a0 + 1, a0 + 2);
        } else {
            self.copy(end, a0 + 1);
        }
        self.compare(c, Compare::Gt, end, len);
        self.branch(c, false, ok);
        self.bind(bad);
        self.throw_new("System.ArgumentOutOfRangeException", "Index and length must refer to a location within the string.");
        self.bind(ok);
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// A `[ThreadStatic]` field: one value per thread id, in a map held by a global.
    pub fn thread_static(&mut self, op: OpCode, name: &str, rep: Rep) -> Result<(), String> {
        let table = format!("{name}$thread");
        let (m, id, has, pair, v, ready) = (self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1), self.label());
        let store = !matches!(op, OpCode::Ldsfld | OpCode::Ldsflda);
        let value = if store { Some(self.pop()?.0) } else { None };
        self.get_global_or_nil(m, &table);
        self.branch_nil(m, false, ready);
        self.new_table(m, abi::MAP);
        self.set_global(&table, m);
        self.bind(ready);
        self.current_thread(id);
        let entry = self.label();
        self.copy(has, m);
        self.copy(has + 1, id);
        self.library(pair, I::MapHas, [has, has + 1]);
        self.branch(pair, true, entry);
        self.default(v, rep)?;
        self.emit(Op::SetIndex { on: m, key: id, src: v });
        self.bind(entry);
        match (op, value) {
            (OpCode::Ldsflda, _) if rep.is_struct() => {
                let d = self.push(K::O);
                self.emit(Op::GetIndex { dst: d, on: m, key: id });
            }
            (OpCode::Ldsflda, _) => {
                let d = self.push(K::O);
                self.pair(d, m, id);
            }
            (OpCode::Ldsfld, _) => {
                let d = self.push(rep.kind());
                self.emit(Op::GetIndex { dst: d, on: m, key: id });
                if rep.is_struct() { self.emit(Op::CopyValue { dst: d, src: d }); }
            }
            (_, Some(v)) => {
                self.narrow(v, rep);
                if rep.is_struct() { self.emit(Op::CopyValue { dst: v, src: v }); }
                self.emit(Op::SetIndex { on: m, key: id, src: v });
            }
            _ => {}
        }
        Ok(())
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = a callback that cancels the source in `R(source)`.
    fn cancel_callback(&mut self, dst: usize, source: usize) -> Result<(), String> {
        let key = self.cancel_function()?;
        let b = self.tmp(2);
        self.emit(Op::Closure { dst: b, function: key, captures: vec![] });
        self.copy(b + 1, source);
        self.library(dst, I::Bind, [b, b + 1]);
        Ok(())
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// Runs the started threads that have not finished, once they are the only way forward.
    pub(super) fn run_pending_threads(&mut self) {
        let (f, skip) = (self.tmp(1), self.label());
        self.get_global_or_nil(f, "$thread.drain");
        self.branch_nil(f, true, skip);
        self.call_value(f, &[], None);
        self.bind(skip);
    }

    /// Lets the other threads run: the running thread yields, or the main thread schedules them.
    pub(super) fn thread_pause(&mut self) -> Result<(), String> {
        let key = self.thread_sleep()?;
        self.call_key(key, &[], None);
        Ok(())
    }

    fn yield_thread(&mut self) {
        let f = self.tmp(1);
        self.constant(f, Const::Native(I::CoroutineYield));
        self.call_value(f, &[], None);
    }

    /// A thread body: the delegate runs inside a coroutine, which the scheduler steps.
    fn thread_main(&mut self) -> Result<FuncId, String> {
        self.g.synth("$thread.main", 1, |tx| {
            let w = tx.tmp(2);
            tx.get_field(w, 0, ENTRY);
            tx.get_field(w + 1, 0, VALUE);
            tx.invoke_delegate(w, 2, false);
            tx.set_int(0, DONE, 1);
            Ok(())
        })
    }

    fn thread_step(&mut self) -> Result<FuncId, String> {
        self.g.synth("$thread.step", 1, |tx| {
            let (c, co, old, id, st, dead, r, end) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label());
            tx.flag_of(c, 0, DONE);
            tx.branch(c, true, end);
            tx.get_field(co, 0, "co");
            tx.current_thread(old);
            tx.get_field(id, 0, "id");
            tx.set_global("$thread.id", id);
            tx.library(r, I::CoroutineStep, [co]);
            tx.set_global("$thread.id", old);
            tx.library(st, I::CoroutineStatus, [co]);
            tx.constant(dead, Const::text("dead"));
            tx.compare(c, Compare::Eq, st, dead);
            tx.branch(c, false, end);
            tx.set_int(0, DONE, 1);
            tx.bind(end);
            Ok(())
        })
    }

    /// Steps every started thread once and returns how many are still alive.
    fn thread_round(&mut self) -> Result<FuncId, String> {
        self.g.synth("$thread.round", 0, |tx| {
            let step = tx.thread_step()?;
            let (l, n, i, one, z, c, t, live, none, top, end, next) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label(), tx.label(), tx.label());
            tx.int32(live, 0);
            tx.int32(one, 1);
            tx.int32(z, 0);
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, true, none);
            tx.emit(Op::Length { dst: n, src: l });
            tx.int32(i, 0);
            tx.bind(top);
            tx.compare(c, Compare::Lt, i, n);
            tx.branch(c, false, end);
            tx.emit(Op::GetIndex { dst: t, on: l, key: i });
            tx.call_key(step, &[t], None);
            tx.flag_of(c, t, DONE);
            tx.branch(c, true, next);
            tx.binary(live, Arith::Add, live, one);
            tx.bind(next);
            tx.binary(i, Arith::Add, i, one);
            tx.jump(top);
            tx.bind(end);
            tx.bind(none);
            tx.emit(Op::Return { values: Args::one(live) });
            Ok(())
        })
    }

    /// Schedules rounds until no thread is alive, or `cap` rounds went by.
    fn thread_idle(&mut self, name: &str, cap: i32) -> Result<FuncId, String> {
        self.g.synth(name, 0, move |tx| {
            let round = tx.thread_round()?;
            let (i, one, lim, z, c, live, ran, top, end) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label());
            tx.int32(i, 0);
            tx.int32(one, 1);
            tx.int32(z, 0);
            tx.int32(lim, cap);
            tx.bind(top);
            tx.call_key(round, &[], Some(live));
            tx.library(ran, I::RunJob, []);
            tx.compare(c, Compare::Gt, live, z);
            tx.branch(c, false, end);
            tx.binary(i, Arith::Add, i, one);
            tx.compare(c, Compare::Lt, i, lim);
            tx.branch(c, false, end);
            tx.jump(top);
            tx.bind(end);
            Ok(())
        })
    }

    fn thread_sleep(&mut self) -> Result<FuncId, String> {
        self.g.synth("$thread.sleep", 0, |tx| {
            let idle = tx.thread_idle("$thread.settle", 1000)?;
            let (y, main, end) = (tx.tmp(1), tx.label(), tx.label());
            tx.library(y, I::CoroutineIsYieldable, []);
            tx.branch(y, false, main);
            tx.yield_thread();
            tx.jump(end);
            tx.bind(main);
            tx.call_key(idle, &[], None);
            tx.bind(end);
            Ok(())
        })
    }

    /// Waits until the predicate in register 0 holds: a thread yields, the main thread runs the others.
    fn thread_block(&mut self) -> Result<FuncId, String> {
        self.g.synth("$thread.block", 1, |tx| {
            let round = tx.thread_round()?;
            let (i, one, lim, z, c, live, r, y, ran, top, main, cont, end) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label(), tx.label(), tx.label());
            tx.int32(i, 0);
            tx.int32(one, 1);
            tx.int32(z, 0);
            tx.int32(lim, 100_000);
            tx.bind(top);
            tx.call_value(0, &[], Some(r));
            tx.branch(r, true, end);
            tx.library(y, I::CoroutineIsYieldable, []);
            tx.branch(y, false, main);
            tx.yield_thread();
            tx.jump(top);
            tx.bind(main);
            tx.call_key(round, &[], Some(live));
            tx.library(ran, I::RunJob, []);
            tx.compare(c, Compare::Gt, live, z);
            tx.branch(c, true, cont);
            tx.branch(ran, false, end);
            tx.bind(cont);
            tx.binary(i, Arith::Add, i, one);
            tx.compare(c, Compare::Lt, i, lim);
            tx.branch(c, false, end);
            tx.jump(top);
            tx.bind(end);
            tx.call_value(0, &[], Some(r));
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    /// Blocks until the function `pred`, bound to the object in `R(obj)`, returns true.
    fn block_until(&mut self, pred: FuncId, obj: usize) -> Result<(), String> {
        let block = self.thread_block()?;
        let (b, p) = (self.tmp(2), self.tmp(1));
        self.emit(Op::Closure { dst: b, function: pred, captures: vec![] });
        self.copy(b + 1, obj);
        self.library(p, I::Bind, [b, b + 1]);
        self.call_key(block, &[p], None);
        Ok(())
    }

    fn available_predicate(&mut self) -> Result<FuncId, String> {
        self.g.synth("$semaphore.available", 1, |tx| {
            let (r, c, z) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.get_field(c, 0, COUNT);
            tx.int32(z, 0);
            tx.compare(r, Compare::Gt, c, z);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    fn field_predicate(&mut self, name: &str, field: &'static str) -> Result<FuncId, String> {
        self.g.synth(name, 1, move |tx| {
            let r = tx.tmp(1);
            tx.get_field(r, 0, field);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    fn thread_start(&mut self, thread: usize) -> Result<(), String> {
        let key = self.g.synth("$thread.start", 1, |tx| {
            let (main, step, idle) = (tx.thread_main()?, tx.thread_step()?, tx.thread_idle("$thread.drain", 100_000)?);
            let (id, one, ok, b, f, co, l, have, pair, r) =
                (tx.tmp(1), tx.tmp(1), tx.label(), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.tmp(2), tx.tmp(1));
            tx.get_global_or_nil(id, "$thread.count");
            tx.branch_nil(id, false, ok);
            tx.int32(id, 1);
            tx.bind(ok);
            tx.int32(one, 1);
            tx.binary(id, Arith::Add, id, one);
            tx.set_global("$thread.count", id);
            tx.set_field(0, "id", id);
            tx.emit(Op::Closure { dst: b, function: main, captures: vec![] });
            tx.copy(b + 1, 0);
            tx.library(f, I::Bind, [b, b + 1]);
            tx.library(co, I::CoroutineCreate, [f]);
            tx.set_field(0, "co", co);
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, false, have);
            tx.new_table(l, abi::LIST);
            tx.set_global("$thread.pending", l);
            tx.bind(have);
            tx.copy(pair, l);
            tx.copy(pair + 1, 0);
            tx.library(r, I::ListPush, [pair, pair + 1]);
            tx.emit(Op::Closure { dst: f, function: idle, captures: vec![] });
            tx.set_global("$thread.drain", f);
            tx.call_key(step, &[0], None);
            Ok(())
        })?;
        self.call_key(key, &[thread], None);
        Ok(())
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// A function of (milliseconds, token) giving a task that completes after the delay, or is
    /// canceled when the token is.
    pub(super) fn delay_with_token(&mut self) -> Result<FuncId, String> {
        let cancel = self.g.synth("$delay.cancel", 1, |tx| {
            let (f, e, c) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.canceled_exception(e, c);
            tx.field_of(f, 0, REJECT);
            tx.call_value(f, &[e], None);
            Ok(())
        })?;
        self.g.synth("$task.delay", 2, move |tx| {
            let (m, t, f, r, c, l, b, cb, pair, pending, done) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(2), tx.label(), tx.label());
            tx.task_source(m)?;
            tx.library(t, I::PromiseTimer, [0]);
            tx.field_of(f, m, RESOLVE);
            tx.after(r, t, f);
            tx.branch_nil(1, true, done);
            tx.flag_of(c, 1, CANCELED);
            tx.branch(c, false, pending);
            tx.call_key(cancel, &[m], None);
            tx.jump(done);
            tx.bind(pending);
            tx.emit(Op::Closure { dst: b, function: cancel, captures: vec![] });
            tx.copy(b + 1, m);
            tx.library(cb, I::Bind, [b, b + 1]);
            tx.get_field(l, 1, CALLBACKS);
            tx.copy(pair, l);
            tx.copy(pair + 1, cb);
            tx.library(r, I::ListPush, [pair, pair + 1]);
            tx.bind(done);
            tx.field_of(r, m, PROMISE);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `R(dst)` = the frames recorded on the exception `R(exc)`, or NIL when none were.
    pub(super) fn exception_trace(&mut self, dst: usize, exc: usize) {
        let p = self.tmp(2);
        self.copy(p, exc);
        self.constant(p + 1, Const::text("$trace"));
        self.library(dst, I::RawGet, [p, p + 1]);
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `lock` and `Monitor`: owners and waiters, tracked once the program has threads.
    pub(super) fn monitor_member(&mut self, name: &str, a0: usize, n: usize) -> Result<(), String> {
        match name {
            "Enter" => {
                let key = self.monitor_enter()?;
                self.call_key(key, &[a0], None);
                if n == 2 {
                    self.int32(a0 + 2, 1);
                    self.store_through(a0 + 1, a0 + 2);
                }
            }
            "Exit" => {
                let key = self.monitor_exit()?;
                self.call_key(key, &[a0], None);
            }
            "Wait" => {
                let key = self.monitor_wait()?;
                self.call_key(key, &[a0], Some(a0));
            }
            _ => {
                let key = self.monitor_pulse(name == "PulseAll")?;
                self.call_key(key, &[a0], None);
            }
        }
        Ok(())
    }

    fn monitor_state(&mut self) -> Result<FuncId, String> {
        self.g.synth("$monitor.get", 1, |tx| {
            let (m, has, mon, l, ready, found, out) = (tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.label(), tx.label(), tx.label());
            tx.get_global_or_nil(m, "$monitors");
            tx.branch_nil(m, false, ready);
            tx.new_table(m, abi::MAP);
            tx.set_global("$monitors", m);
            tx.bind(ready);
            tx.copy(has, m);
            tx.copy(has + 1, 0);
            tx.library(has, I::MapHas, [has, has + 1]);
            tx.branch(has, true, found);
            tx.new_table(mon, abi::OBJECT);
            tx.set_int(mon, "count", 0);
            tx.set_int(mon, "owner", 0);
            tx.new_table(l, abi::LIST);
            tx.set_field(mon, "waiters", l);
            tx.emit(Op::SetIndex { on: m, key: 0, src: mon });
            tx.jump(out);
            tx.bind(found);
            tx.emit(Op::GetIndex { dst: mon, on: m, key: 0 });
            tx.bind(out);
            tx.emit(Op::Return { values: Args::one(mon) });
            Ok(())
        })
    }

    fn free_predicate(&mut self) -> Result<FuncId, String> {
        self.g.synth("$monitor.free", 1, |tx| {
            let (r, c, z) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.get_field(c, 0, "count");
            tx.int32(z, 0);
            tx.compare(r, Compare::Eq, c, z);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    fn monitor_enter(&mut self) -> Result<FuncId, String> {
        self.g.synth("$monitor.enter", 1, |tx| {
            let (state, free) = (tx.monitor_state()?, tx.free_predicate()?);
            let (l, m, cur, c, z, o, take, end) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label());
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, true, end);
            tx.call_key(state, &[0], Some(m));
            tx.current_thread(cur);
            tx.get_field(c, m, "count");
            tx.int32(z, 0);
            tx.compare(c, Compare::Gt, c, z);
            tx.branch(c, false, take);
            tx.get_field(o, m, "owner");
            tx.compare(c, Compare::Eq, o, cur);
            tx.branch(c, true, take);
            tx.block_until(free, m)?;
            tx.bind(take);
            tx.get_field(c, m, "count");
            tx.binary(c, Arith::Add, c, Const::Int32(1));
            tx.set_field(m, "count", c);
            tx.set_field(m, "owner", cur);
            tx.bind(end);
            Ok(())
        })
    }

    fn monitor_exit(&mut self) -> Result<FuncId, String> {
        self.g.synth("$monitor.exit", 1, |tx| {
            let state = tx.monitor_state()?;
            let (l, m, c, z, end, still) = (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label());
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, true, end);
            tx.call_key(state, &[0], Some(m));
            tx.get_field(c, m, "count");
            tx.int32(z, 0);
            tx.compare(z, Compare::Gt, c, z);
            tx.branch(z, false, end);
            tx.binary(c, Arith::Sub, c, Const::Int32(1));
            tx.set_field(m, "count", c);
            tx.int32(z, 0);
            tx.compare(z, Compare::Gt, c, z);
            tx.branch(z, true, still);
            tx.set_int(m, "owner", 0);
            tx.bind(still);
            tx.bind(end);
            Ok(())
        })
    }

    fn monitor_wait(&mut self) -> Result<FuncId, String> {
        self.g.synth("$monitor.wait", 1, |tx| {
            let (state, free) = (tx.monitor_state()?, tx.free_predicate()?);
            let signaled = tx.field_predicate("$monitor.signaled", "signaled")?;
            let (l, m, tok, waiters, pair, r, saved, cur, end) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(2), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label());
            tx.int32(r, 1);
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, true, end);
            tx.call_key(state, &[0], Some(m));
            tx.new_table(tok, abi::OBJECT);
            tx.set_int(tok, "signaled", 0);
            tx.get_field(waiters, m, "waiters");
            tx.copy(pair, waiters);
            tx.copy(pair + 1, tok);
            tx.library(l, I::ListPush, [pair, pair + 1]);
            tx.get_field(saved, m, "count");
            tx.set_int(m, "count", 0);
            tx.set_int(m, "owner", 0);
            tx.block_until(signaled, tok)?;
            tx.block_until(free, m)?;
            tx.current_thread(cur);
            tx.set_field(m, "count", saved);
            tx.set_field(m, "owner", cur);
            tx.bind(end);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    fn monitor_pulse(&mut self, all: bool) -> Result<FuncId, String> {
        self.g.synth(if all { "$monitor.pulse_all" } else { "$monitor.pulse" }, 1, move |tx| {
            let state = tx.monitor_state()?;
            let (l, m, waiters, n, z, c, tok, one, top, end) =
                (tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.tmp(1), tx.label(), tx.label());
            tx.get_global_or_nil(l, "$thread.pending");
            tx.branch_nil(l, true, end);
            tx.call_key(state, &[0], Some(m));
            tx.get_field(waiters, m, "waiters");
            tx.int32(z, 0);
            tx.int32(one, 1);
            tx.bind(top);
            tx.emit(Op::Length { dst: n, src: waiters });
            tx.compare(c, Compare::Gt, n, z);
            tx.branch(c, false, end);
            tx.library(tok, I::ListShift, [waiters]);
            tx.set_int(tok, "signaled", 1);
            if all { tx.jump(top); }
            tx.bind(end);
            Ok(())
        })
    }

    fn promise_done_predicate(&mut self) -> Result<FuncId, String> {
        self.g.synth("$promise.done", 1, |tx| {
            let (r, s, z) = (tx.tmp(1), tx.tmp(1), tx.tmp(1));
            tx.library(s, I::PromiseState, [0]);
            tx.int32(z, 0);
            tx.compare(r, Compare::Gt, s, z);
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        })
    }

    /// Sleeps the running thread for the milliseconds in `R(ms)` on the shared timers.
    pub(super) fn thread_sleep_for(&mut self, ms: usize) -> Result<(), String> {
        let (p, pred) = (self.tmp(1), self.promise_done_predicate()?);
        self.library(p, I::PromiseTimer, [ms]);
        self.block_until(pred, p)
    }
}
