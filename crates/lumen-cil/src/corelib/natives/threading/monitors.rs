//! A CLR thin lock lives in a word just before the managed object's
//! method table. That word belongs to the counted heap in Lumen. Always
//! use CoreLib's inflated Lock representation, attached by a dependent
//! handle. CoreLib still owns recursion, timeouts, waiting and pulses.
//!
//! Entering a lock can suspend a worker. Emit a real VM Call so the
//! entire continuation lives in its coroutine, including the lock owner,
//! the arguments of a synchronized method and its exception handler.

use super::{throw, Runtime, Value, R};
use crate::exceptions::{EhClause, EhKind, EhRegion, EhTables};
use crate::extops;
use crate::heap::{alloc, ref_word, NativeEntry, NativeFn, ObjData, NO_TYPE};
use crate::metadata::SigType;
use crate::runtime::VmThread;
use crate::translate::CilProto;
use crate::types::{MethodId, TypeId, CORELIB};
use cildec::TableId;
use lumen_vm::bytecode::{Builder, Closure, Lang, Op, Proto};

const LOCK: &str = "System.Threading.Lock";
const HEADER: &str = "System.Threading.ObjectHeader";
const MONITOR: &str = "System.Threading.Monitor";

/// In older CoreLibs the header methods do the whole operation. In newer
/// ones the result enum selects Monitor's own managed slow path instead.
enum Adapter {
    GetLock,
    SlowPath,
    RawHeader,
    Call(&'static str),
}

fn adapter(rt: &Runtime, m: MethodId) -> Option<Adapter> {
    use SigType::{Bool, Class, Object, ValueType, Void, I4};

    let md = rt.ts.method(m);
    let owner = rt.ts.ty(md.owner).name.as_ref();
    if !matches!(owner, HEADER | MONITOR) || !md.is_static() || md.inst.is_some()
        || rt.ts.universe.loaded_in(0, CORELIB) != Some(md.asm)
    {
        return None;
    }
    let sig = md.sig();
    if sig.has_this || sig.vararg || sig.unmanaged || sig.generic_arity != 0 {
        return None;
    }
    let asm = rt.ts.universe.get(md.asm);
    match (owner, md.name, sig.params.as_slice(), &sig.ret) {
        (HEADER | MONITOR, "GetLockObject", [Object], Class(t))
            if t.table() == Some(TableId::TypeDef) && asm.find_type("System.Threading", "Lock") == Some(t.rid()) =>
        {
            Some(Adapter::GetLock)
        }
        (HEADER, "TryAcquireThinLock" | "TryAcquireThinLockSpin" | "AcquireInternal" | "Release" | "IsAcquired", [Object], ValueType(t))
            if t.table() == Some(TableId::TypeDef)
                && asm.nested_type(rt.ts.ty(md.owner).def?.rid, "HeaderLockResult") == Some(t.rid()) =>
        {
            Some(Adapter::SlowPath)
        }
        (HEADER, "AcquireThinLock", [Object], Void) => Some(Adapter::Call("Enter")),
        (HEADER, "TryAcquireThinLock", [Object, I4], Bool) => Some(Adapter::Call("TryEnter_Outlined")),
        (HEADER, "Release", [Object], Void) => Some(Adapter::Call("Exit")),
        (HEADER, "IsAcquired", [Object], Bool) => Some(Adapter::Call("get_IsHeldByCurrentThread")),
        (HEADER, "GetHeaderPtr", [SigType::Ptr(from)], SigType::Ptr(to))
            if **from == SigType::U1 && **to == I4 => Some(Adapter::RawHeader),
        _ => None,
    }
}

/// In particular, distinguish TryEnter(int) from TryEnter(TimeSpan).
fn lock_method(rt: &mut Runtime, name: &'static str) -> Result<MethodId, String> {
    let (params, ret): (&[SigType], _) = match name {
        "TryEnter_Outlined" => (&[SigType::I4], SigType::Bool),
        "get_IsHeldByCurrentThread" => (&[], SigType::Bool),
        _ => (&[], SigType::Void),
    };
    let key = (name, params.len());
    if let Some(&m) = rt.threads.lock_methods.get(&key) {
        return Ok(m);
    }
    let ty = rt.ts.known_type(LOCK)?;
    let find = |name: &str| rt.ts.ty(ty).methods.iter().copied().find(|&m| {
        let md = rt.ts.method(m);
        if md.name != name || md.is_static() {
            return false;
        }
        let sig = md.sig();
        sig.has_this && !sig.unmanaged && !sig.vararg && sig.generic_arity == 0
            && sig.params.as_slice() == params && sig.ret == ret
    });
    let method = find(name).or_else(|| if name == "TryEnter_Outlined" { find("TryEnter") } else { None })
        .ok_or_else(|| format!("{LOCK}::{name} is missing"))?;
    rt.threads.lock_methods.insert(key, method);
    Ok(method)
}

fn check_key(rt: &mut Runtime, key: &Value) -> R<()> {
    if ref_word(key) == 0 {
        return Err(throw(rt, "System.ArgumentNullException", "Value cannot be null. (Parameter 'obj')"));
    }
    Ok(())
}

fn slow_path(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    check_key(rt, &args[0])?;
    Ok(Value::i4(2)) // ObjectHeader.HeaderLockResult.UseSlowPath
}

fn get_lock(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let obj = &args[0];
    check_key(rt, obj)?;
    if let Some(lock) = rt.finalizers.handles.monitor(obj) {
        return Ok(lock);
    }
    let ctor = lock_method(rt, ".ctor");
    let ctor = rt.lift(ctor)?;
    let lock = rt.new_object(rt.ts.method(ctor).owner)?;
    let f = rt.method_value(ctor);
    rt.call_func(f, std::slice::from_ref(&lock))?;
    // Class initialization may have entered a monitor on this object.
    Ok(rt.finalizers.handles.attach_monitor(obj, lock))
}

fn synchronized_lock(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    if args[0].is_null() {
        return rt.null_ref();
    }
    get_lock(rt, args)
}

/// The lock is already owned. Keep the receiver live, isolate the pending
/// struct buffer and pin transfers, and undo its counted stores if Exit
/// throws instead of handing the result back to the original caller.
fn synchronized_exit(rt: &mut Runtime, args: &[Value]) -> R<Value> {
    let [_key, lock, result, layout] = args else { return rt.bad_program("invalid synchronized exit") };
    // Exit was resolved while constructing the wrapper. Keep this call at
    // four arguments so the native bridge needs no heap argument vector.
    let release = rt.preserving_return(|rt| {
        let exit = lock_method(rt, "Exit");
        let exit = rt.lift(exit)?;
        let f = rt.method_value(exit);
        rt.call_func(f, std::slice::from_ref(lock))
    });
    if let Err(exception) = release {
        if let (Value::Ptr(address), Some(ty)) = (result, layout.as_integer()) {
            rt.discard_return_buffer(TypeId(ty as u32), *address);
        }
        return Err(exception);
    }
    Ok(Value::Null)
}

fn native(name: &'static str, f: NativeEntry) -> Value {
    Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { name: name.into(), f })))
}

fn put(b: &mut Builder<Runtime>, reg: u8, value: Value) {
    let k = b.konst(value);
    b.load_k(reg, k);
}

fn finish(b: Builder<Runtime>, method: MethodId, eh: EhTables) -> Result<Proto<Runtime>, String> {
    b.finish(CilProto { method, lookups: Vec::new(), eh }).map_err(|e| e.to_string())
}

impl Runtime {
    pub(crate) fn is_monitor_method(&self, method: MethodId) -> bool {
        adapter(self, method).is_some()
    }

    /// Synthesize this adapter before considering IL or a cached image.
    /// No instruction may inspect the memory preceding the method table.
    pub(crate) fn monitor_thunk(&mut self, method: MethodId) -> Result<Option<Proto<Runtime>>, String> {
        let Some(op) = adapter(self, method) else { return Ok(None) };
        let sig = self.ts.method(method).sig();
        let nargs = sig.arg_count() as u8;
        let results = 1 + u8::from(sig.returns_value());
        let mut b = Builder::new(&self.ts.method_name(method), nargs, false);
        let lookup = match op {
            Adapter::RawHeader => return Err("ObjectHeader.GetHeaderPtr requires a CoreCLR object header".into()),
            Adapter::SlowPath => native("ObjectHeader.UseSlowPath", slow_path),
            _ => native("Monitor.GetLockObject", get_lock),
        };
        // R0 keeps the key alive. R1 is the optional timeout. Fetch the
        // lock into R3, immediately after the managed callee in R2.
        put(&mut b, 3, lookup);
        b.abc(Op::Move, 4, 0, 0);
        b.abc(Op::Call, 3, 2, 2);
        if let Adapter::Call(name) = op {
            let target = lock_method(self, name)?;
            put(&mut b, 2, self.method_value(target));
            if nargs == 2 {
                b.abc(Op::Move, 4, 1, 0);
            }
            b.abc(Op::Call, 2, nargs + 1, results);
            b.abc(Op::Return, 2, results, 0);
        } else {
            b.abc(Op::Return, 3, 2, 0);
        }
        finish(b, method, EhTables::default()).map(Some)
    }

    /// Only the outer closure is installed on the public MethodFn. Its
    /// private body retains its original generic dictionary and recursively
    /// calling the method still enters the monitor through this wrapper.
    pub(crate) fn synchronized_closure(&mut self, th: &mut VmThread, method: MethodId) -> R<Closure<Runtime>> {
        let md = self.ts.method(method);
        let (owner, is_static) = (md.owner, md.is_static());
        if !is_static && self.ts.is_value_type(owner) {
            return self.bad_program("a synchronized method requires a reference receiver");
        }
        let body = self.build_closure(th, method, false)?;
        let nargs = body.proto.nparams;
        if nargs > 250 || (!is_static && nargs == 0) {
            return self.bad_program("invalid synchronized method argument window");
        }
        let results = 1 + u8::from(self.ts.method(method).sig().returns_value());
        let layout = body.proto.insns().find_map(|(_, i)| {
            (i.opcode() == extops::RETV).then_some(Value::i4(i.aux as i32))
        }).unwrap_or_default();
        let body = self.new_closure(body);
        let enter = lock_method(self, "Enter");
        let enter = self.lift(enter)?;
        // Resolve Exit before taking the lock, so it cannot be missing
        // while a counted return value is in flight.
        let exit = lock_method(self, "Exit");
        self.lift(exit)?;

        // R0 and R1 keep the monitor key and lock live. R2 holds an
        // exception, R3 the private body and then its result. Make the
        // incoming arguments the body's call window without aliasing the
        // two calls used to take the monitor above that window.
        let mut b = Builder::new(&format!("<synchronized> {}", self.ts.method_name(method)), nargs, false);
        let top = nargs + 4;
        b.reserve_wide((usize::from(top) + 2).max(10));
        for arg in (0..nargs).rev() {
            b.abc(Op::Move, 4 + arg, arg, 0);
        }
        if is_static {
            put(&mut b, 0, self.type_object(owner)?);
        }
        put(&mut b, top, native("Synchronized.GetLock", synchronized_lock));
        b.abc(Op::Move, top + 1, 0, 0);
        b.abc(Op::Call, top, 2, 2);
        b.abc(Op::Move, 1, top, 0);
        put(&mut b, top, self.method_value(enter));
        b.abc(Op::Move, top + 1, 1, 0);
        b.abc(Op::Call, top, 2, 1);

        b.abc(Op::LoadNil, 2, 0, 0);
        put(&mut b, 3, body);
        let handler = b.jump(Op::PushHandler, 2);
        b.abc(Op::Call, 3, nargs + 1, results);
        b.abc(Op::PopHandler, 0, 0, 0);
        if results == 1 {
            b.abc(Op::LoadNil, 3, 0, 0);
        }
        put(&mut b, 4, Value::i4(0));

        // R4 is free after the body call. A normal continuation is an
        // I4, while EH_ENTER puts the exception continuation here as I8.
        let entry_pc = b.pc();
        put(&mut b, 5, native("Synchronized.Exit", synchronized_exit));
        b.abc(Op::Move, 6, 0, 0);
        b.abc(Op::Move, 7, 1, 0);
        b.abc(Op::Move, 8, 3, 0);
        put(&mut b, 9, layout);
        b.abc(Op::Call, 5, 5, 1);
        b.ext(extops::ENDFINALLY, 4, 2, 1);
        b.aux(0);
        let done = b.pc();
        b.abc(Op::Return, 3, results, 0);

        let stub_pc = b.pc();
        if let Err(e) = b.here(handler) {
            return self.bad_program(e.to_string());
        }
        b.abc(Op::LoadNil, 3, 0, 0);
        b.ext(extops::EH_ENTER, 2, 0, 0);
        b.aux(0);
        b.abc(Op::Return, 0, 1, 0);

        let eh = EhTables {
            transparent_adapter: true,
            regions: vec![EhRegion {
                stub_pc,
                exc_reg: 2,
                stack_reg: 2,
                clauses: vec![EhClause { kind: EhKind::Finally, entry_pc, finally: 0, cont_reg: 4 }],
            }],
            conts: vec![vec![done]],
        };
        let proto = self.lift(finish(b, method, eh))?;
        Ok(Closure { proto: proto.into(), upvals: Box::default() })
    }
}
