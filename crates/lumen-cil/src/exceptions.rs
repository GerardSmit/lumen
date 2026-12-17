//! Exception handling (P1-3): `try` / `catch` / `filter` / `finally` / `fault` regions on the
//! shared unwind (`lumen_vm::exec::unwind`, `PushHandler` / `PopHandler`), `throw`, `rethrow`,
//! `leave` through finalisers, stack traces, and the runtime-raised exceptions (`RtExc` in
//! `runtime.rs` become real `System.*Exception` instances). Extension-op range: 192..=207.
//!
//! # Regions and the two passes
//!
//! The translator (`translate/eh.rs`) gives every protected range a `PushHandler` at its first
//! instruction and an [`EhRegion`] stub after the body. A throw unwinds frame by frame through the
//! shared loop; each handler it pops lands on the region's `EH_ENTER`, which runs the CLI's two
//! passes on top of that:
//!
//! 1. *Search.* An exception that is new (not one this module is already unwinding) is looked up
//!    from the region it reached outwards over every frame still on the thread: catch clauses
//!    test the type, filters run (as protos of their own over a copy of the owning frame's
//!    arguments and locals, so they see the state of the throw). The first catching clause is
//!    recorded as `(handler stack index, clause)`; none means the exception is unhandled and no
//!    ordinary finally runs. Synchronized runtime adapters must still release their lock.
//! 2. *Unwind.* Each region the exception reaches either is the recorded one (its handler runs and
//!    the exception is caught), runs its finally or fault clause and keeps unwinding from
//!    `endfinally`, or just passes the exception on (`continuing` marks the re-raise, so the
//!    search is not repeated and the debugger sees one throw).
//!
//! Filters therefore run before any finally between the throw and the catching clause.
//!
//! # Exception objects
//!
//! Runtime-raised errors build the `System.*Exception` instance of CoreLib directly (message and
//! `HResult` set from the tables below), so no constructor or resource lookup runs while raising
//! one. The stack trace is a [`TraceFrame`] list in the exception's `_stackTrace` field (an
//! opaque object to managed code), extended by `Lang::throw_at` for every frame the exception
//! passes; `Exception.GetStackTrace` is replaced by a native that formats it.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::bytecode::{call1, ExtCtx, ExtFlow, Proto, Site};

use crate::extops;
use crate::heap::{alloc, payload, Obj, ObjData, NO_TYPE};
use crate::metadata::SigType;
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::types::{MethodId, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

fn text_value(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => crate::objects::text_of(v),
    }
}

#[derive(Clone)]
pub enum EhKind {
    Catch(TypeId),
    Filter { func: Value, nregs: usize },
    Finally,
    Fault,
}

#[derive(Clone)]
pub struct EhClause {
    pub kind: EhKind,
    pub entry_pc: usize,
    pub finally: usize,
    pub cont_reg: u8,
}

#[derive(Clone)]
pub struct EhRegion {
    pub stub_pc: usize,
    pub exc_reg: u8,
    pub stack_reg: u8,
    pub clauses: Vec<EhClause>,
}

#[derive(Clone, Default)]
pub struct EhTables {
    /// Runtime call adapter, e.g. a synchronized entry or a class guard.
    /// Its cleanup participates in exception search without adding a user frame.
    pub transparent_adapter: bool,
    pub regions: Vec<EhRegion>,
    pub conts: Vec<Vec<usize>>,
}

impl EhTables {
    /// The tables of the same code with its instructions moved (`map[old] = new`).
    pub(crate) fn moved(&self, map: &[usize]) -> EhTables {
        let mut t = self.clone();
        for r in &mut t.regions {
            r.stub_pc = map[r.stub_pc];
            for c in &mut r.clauses {
                c.entry_pc = map[c.entry_pc];
            }
        }
        t.conts.iter_mut().flatten().for_each(|pc| *pc = map[*pc]);
        t
    }
}

/// One entry of an exception's stack trace: a method and the IL offset it was at. `method` is
/// `None` for the "end of stack trace from previous location" marker of a `rethrow`.
#[derive(Clone, Copy, Debug)]
pub struct TraceFrame {
    pub method: Option<MethodId>,
    pub il: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Target {
    #[default]
    None,
    Handler(usize, usize),
    Unhandled,
}

#[derive(Clone, Copy)]
struct ExcLayout {
    ty: TypeId,
    message: u32,
    hresult: u32,
    stack_trace: u32,
    inner: u32,
}

#[derive(Default)]
pub struct EhState {
    pub(crate) thread: ThreadUnwind,
    /// The original exception from a terminated worker, kept separate
    /// from the uncatchable signal that stops the other managed stacks.
    pub(crate) worker_failure: Option<Value>,
    layout: Option<ExcLayout>,
    types: HashMap<String, Option<TypeId>>,
    pub(crate) failed_init: HashMap<TypeId, Value>,
}

/// A parked finally or filter keeps its own exception search. The
/// exception layout and failed class initializers belong to the runtime.
#[derive(Default)]
pub(crate) struct ThreadUnwind {
    continuing: Option<usize>,
    target: Target,
    filter_frames: Vec<usize>,
    foreign: bool,
}

thread_local! {
    /// The types of [`UNCATCHABLE_EXCEPTIONS`], once raised (`u32::MAX` before).
    static UNCATCHABLE: Cell<[u32; 2]> = const { Cell::new([u32::MAX; 2]) };
}

/// A new runtime numbers its types itself.
pub(crate) fn forget_uncatchable() {
    UNCATCHABLE.with(|c| c.set([u32::MAX; 2]));
}

/// The exceptions no handler catches: a stack overflow ends the process, as in CoreCLR, and the
/// host's interrupt ends the run.
const UNCATCHABLE_EXCEPTIONS: [&str; 2] = ["System.StackOverflowException", "System.Threading.ThreadAbortException"];

/// Whether handlers may catch `exc` (see [`UNCATCHABLE_EXCEPTIONS`]).
pub fn catchable(exc: &Value) -> bool {
    match exc {
        Value::Obj(g) => {
            let ty = unsafe { payload(g) }.type_id();
            !UNCATCHABLE.with(|c| c.get().contains(&ty.0))
        }
        _ => true,
    }
}

const CORELIB: &str = "System.Private.CoreLib";

pub(crate) fn hresult(type_name: &str) -> i32 {
    (match type_name {
        "System.NullReferenceException" => 0x80004003u32,
        "System.DivideByZeroException" => 0x80020012,
        "System.OverflowException" => 0x80131516,
        "System.IndexOutOfRangeException" => 0x80131508,
        "System.InvalidCastException" => 0x80004002,
        "System.ArrayTypeMismatchException" => 0x80131503,
        "System.StackOverflowException" => 0x800703E9,
        "System.Threading.ThreadAbortException" => 0x80131530,
        "System.OutOfMemoryException" => 0x8007000E,
        "System.InvalidProgramException" => 0x8013153A,
        "System.ExecutionEngineException" => 0x80131506,
        "System.NotSupportedException" => 0x80131515,
        "System.ArgumentException" => 0x80070057,
        "System.ArgumentNullException" => 0x80004003,
        "System.ArgumentOutOfRangeException" => 0x80131502,
        "System.InvalidOperationException" => 0x80131509,
        "System.TypeLoadException" => 0x80131522,
        "System.TypeInitializationException" => 0x80131534,
        "System.MissingMethodException" => 0x80131513,
        "System.MissingFieldException" => 0x80131511,
        "System.BadImageFormatException" => 0x8007000B,
        "System.Reflection.AmbiguousMatchException" => 0x8000211D,
        "System.IO.FileNotFoundException" => 0x80070002,
        "System.IO.FileLoadException" => 0x80131621,
        _ => 0x80131500,
    }) as i32
}

fn clr_type_name(rt: &Runtime, asm: crate::metadata::AsmId, t: &SigType) -> String {
    let last = |s: String| s.rsplit(['.', '+']).next().unwrap_or("").to_string();
    match t {
        SigType::Void => "Void".into(),
        SigType::Bool => "Boolean".into(),
        SigType::Char => "Char".into(),
        SigType::I1 => "SByte".into(),
        SigType::U1 => "Byte".into(),
        SigType::I2 => "Int16".into(),
        SigType::U2 => "UInt16".into(),
        SigType::I4 => "Int32".into(),
        SigType::U4 => "UInt32".into(),
        SigType::I8 => "Int64".into(),
        SigType::U8 => "UInt64".into(),
        SigType::R4 => "Single".into(),
        SigType::R8 => "Double".into(),
        SigType::String => "String".into(),
        SigType::Object => "Object".into(),
        SigType::IntPtr => "IntPtr".into(),
        SigType::UIntPtr => "UIntPtr".into(),
        SigType::Class(tok) | SigType::ValueType(tok) => last(rt.ts.token_type_name(asm, *tok).unwrap_or_else(|| "?".into())),
        SigType::SzArray(e) => format!("{}[]", clr_type_name(rt, asm, e)),
        SigType::Array(e, shape) => {
            let suffix = if shape.rank == 1 { "*".into() } else { ",".repeat(shape.rank.saturating_sub(1) as usize) };
            format!("{}[{suffix}]", clr_type_name(rt, asm, e))
        }
        SigType::ByRef(e) => format!("{}&", clr_type_name(rt, asm, e)),
        SigType::Ptr(e) => format!("{}*", clr_type_name(rt, asm, e)),
        SigType::Var(n) => format!("!{n}"),
        SigType::MVar(n) => format!("!!{n}"),
        SigType::GenericInst { def, .. } => last(rt.ts.token_type_name(asm, *def).unwrap_or_else(|| "?".into())),
        SigType::Type(t) => last(rt.ts.ty(*t).name.to_string()),
        SigType::TypedRef | SigType::FnPtr(_) => "?".into(),
    }
}

impl Runtime {
    // ---- types and instances ------------------------------------------------------------------

    /// A type of CoreLib by full name (`System.NullReferenceException`).
    pub(crate) fn corelib_type(&mut self, full: &str) -> Option<TypeId> {
        if let Some(t) = self.eh.types.get(full) {
            return *t;
        }
        let found = (|| {
            let asm = self.ts.universe.assembly_named(CORELIB)?;
            let (ns, name) = full.rsplit_once('.').unwrap_or(("", full));
            let d = self.ts.universe.find_in(asm, ns, name)?;
            self.ts.type_from_def(d).ok()
        })();
        self.eh.types.insert(full.to_string(), found);
        found
    }

    fn field_slot(&mut self, t: TypeId, name: &str) -> Option<u32> {
        self.ts.instance_field_auxes(t).ok()?.get(name).copied()
    }

    /// A zero-initialised instance of `t`.
    fn alloc_object(&mut self, t: TypeId) -> Option<Value> {
        self.new_object(t).ok()
    }
    fn exc_layout(&mut self) -> Option<ExcLayout> {
        if let Some(l) = self.eh.layout {
            return Some(l);
        }
        let ty = self.corelib_type("System.Exception")?;
        let l = ExcLayout {
            ty,
            message: self.field_slot(ty, "_message")?,
            hresult: self.field_slot(ty, "_HResult")?,
            stack_trace: self.field_slot(ty, "_stackTrace")?,
            inner: self.field_slot(ty, "_innerException")?,
        };
        self.eh.layout = Some(l);
        Some(l)
    }

    fn get_slot(v: &Value, aux: u32) -> Value {
        match v {
            Value::Obj(g) => crate::objects::read_field(g, aux),
            _ => Value::Null,
        }
    }

    fn set_slot(v: &Value, aux: u32, x: Value) {
        if let Value::Obj(g) = v {
            crate::objects::write_field(g, aux, &x);
        }
    }

    pub(crate) fn obj_type(v: &Value) -> Option<TypeId> {
        match v {
            // SAFETY: only the type handle is read.
            Value::Obj(g) => Some(unsafe { payload(g) }.type_id()).filter(|&t| t != NO_TYPE),
            _ => None,
        }
    }
    // ---- exception objects --------------------------------------------------------------------

    /// A new `type_name` exception with `message`.
    pub(crate) fn new_exception(&mut self, type_name: &str, message: &str) -> Option<Value> {
        let t = self.corelib_type(type_name)?;
        let l = self.exc_layout()?;
        let v = self.alloc_object(t)?;
        let m = self.new_string(message).ok()?;
        Self::set_slot(&v, l.message, m);
        Self::set_slot(&v, l.hresult, Value::i4(hresult(type_name)));
        Some(v)
    }

    /// An exception escaping a managed thread has no caller. Do not let
    /// a catch around Join, Sleep or a GC poll handle it on another thread.
    /// The host receives the original exception and stack at run_main.
    pub(crate) fn uncaught_worker(&mut self, e: Value) -> Value {
        if self.interrupted() { return e; }
        self.eh.worker_failure.get_or_insert(e);
        self.exc(RtExc::Interrupted)
    }

    /// The thrown value of a runtime-raised error.
    pub fn exc(&mut self, e: RtExc) -> Value {
        self.eh.thread.continuing = None;
        let (name, msg) = (e.type_name(), e.message());
        match self.new_exception(name, &msg) {
            Some(v) => {
                if let (Some(i), Some(t)) = (UNCATCHABLE_EXCEPTIONS.iter().position(|n| *n == name), Self::obj_type(&v)) {
                    UNCATCHABLE.with(|c| {
                        let mut types = c.get();
                        types[i] = t.0;
                        c.set(types);
                    });
                }
                v
            }
            None => Value::string(format!("{name}: {msg}")),
        }
    }

    /// The `.cctor` of `t` threw `inner`: later uses of the type rethrow the
    /// `TypeInitializationException` wrapping it, and the initialiser does not run again.
    pub(crate) fn type_init_failure(&mut self, t: TypeId, inner: Value) -> Value {
        if !catchable(&inner) {
            return inner;
        }
        let full = self.ts.ty(t).name.to_string();
        if std::env::var_os("LUMEN_CIL_TRACE_ERRORS").is_some() {
            let s = self.exception_summary(&inner);
            eprintln!("cctor of {full} failed: {s}");
        }
        let wrapped = (|| {
            let tie_ty = self.corelib_type("System.TypeInitializationException")?;
            let v = self.new_exception("System.TypeInitializationException", &format!("The type initializer for '{full}' threw an exception."))?;
            let inner_slot = self.exc_layout()?.inner;
            let name_slot = self.field_slot(tie_ty, "_typeName")?;
            Self::set_slot(&v, inner_slot, inner.clone());
            let name = self.new_string(&full).ok()?;
            Self::set_slot(&v, name_slot, name);
            Some(v)
        })()
        .unwrap_or(inner);
        self.eh.failed_init.insert(t, wrapped.clone());
        wrapped
    }

    // ---- stack traces -------------------------------------------------------------------------

    fn trace_object(&mut self, exc: &Value, create: bool) -> Option<lumen_vm::heap::Gc<Obj>> {
        let Value::Obj(g) = exc else { return None };
        let l = self.exc_layout()?;
        let ty = Self::obj_type(exc)?;
        if !self.ts.is_assignable(ty, l.ty) {
            return None;
        }
        let cur = Self::get_slot(exc, l.stack_trace);
        if let Value::Obj(t) = &cur {
            // SAFETY: the kind of an object never changes.
            if !unsafe { payload(t) }.is_managed() && matches!(unsafe { payload(t).data() }, ObjData::Trace(_)) {
                return Some(t.clone());
            }
        }
        if !create {
            return None;
        }
        let _ = g;
        let t = alloc(NO_TYPE, ObjData::Trace(Vec::new()));
        Self::set_slot(exc, l.stack_trace, Value::Obj(t.clone()));
        Some(t)
    }

    fn push_trace(&mut self, exc: &Value, f: TraceFrame) {
        if let Some(t) = self.trace_object(exc, true) {
            if let ObjData::Trace(v) = t.borrow_mut().data_mut() {
                v.push(f);
            }
        }
    }

    fn reset_trace(&mut self, exc: &Value) {
        if let (Some(l), Some(_)) = (self.exc_layout(), Self::obj_type(exc)) {
            if self.trace_object(exc, false).is_some() {
                Self::set_slot(exc, l.stack_trace, Value::Null);
            }
        }
    }

    /// A copy of the trace xc carries so far (null when it has none): what ExceptionDispatchInfo
    /// captures, unaffected by later throws of the exception.
    pub(crate) fn frozen_stack_trace(&mut self, exc: &Value) -> Value {
        match self.trace_object(exc, false) {
            Some(_) => Value::Obj(alloc(NO_TYPE, ObjData::Trace(self.trace_frames(exc)))),
            None => Value::Null,
        }
    }

    /// Exception.RestoreDispatchState put a captured trace back: the next 	hrow continues it
    /// after the nd of stack trace from previous location marker instead of starting a new one.
    pub(crate) fn prepare_foreign_raise(&mut self) {
        self.eh.thread.foreign = true;
    }

    fn continue_foreign_trace(&mut self, exc: &Value) {
        self.eh.thread.foreign = false;
        let Some(l) = self.exc_layout() else { return };
        if self.trace_object(exc, false).is_none() {
            return;
        }
        let mut frames = self.trace_frames(exc);
        frames.push(TraceFrame { method: None, il: 0 });
        Self::set_slot(exc, l.stack_trace, Value::Obj(alloc(NO_TYPE, ObjData::Trace(frames))));
    }

    pub(crate) fn trace_frames(&mut self, exc: &Value) -> Vec<TraceFrame> {
        match self.trace_object(exc, false) {
            // SAFETY: the kind of an object never changes.
            Some(t) => match unsafe { payload(&t).data() } {
                ObjData::Trace(v) => v.clone(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// `Lang::throw_at`: the exception passes `at`.
    pub(crate) fn note_throw(&mut self, exc: &mut Value, at: &Site<'_, Runtime>) {
        if at.proto.data.eh.transparent_adapter
            || (at.raised && self.eh.thread.continuing.is_some_and(|id| id == exc.identity()))
        {
            return;
        }
        if !matches!(exc, Value::Obj(_)) {
            return;
        }
        let frame = TraceFrame { method: Some(at.proto.data.method), il: at.proto.line_at(at.pc) };
        self.push_trace(exc, frame);
    }

    /// Whether m or its declaring type carries `[StackTraceHidden]`.
    fn stack_trace_hidden(&self, m: MethodId) -> bool {
        const HIDDEN: &str = "System.Diagnostics.StackTraceHiddenAttribute";
        self.ts.method_has_attribute(m, HIDDEN) || self.ts.type_has_attribute(self.ts.method(m).owner, HIDDEN)
    }

    /// The line of a stack trace for a frame running `m`.
    pub(crate) fn frame_line(&self, m: MethodId) -> String {
        let md = self.ts.method(m);
        let (owner, asm, rid) = (md.owner, md.asm, md.rid);
        let names = self.ts.universe.get(asm).param_names(rid);
        let params: Vec<String> = md
            .sig()
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ty = clr_type_name(self, asm, p);
                match names.iter().find(|(seq, _)| *seq as usize == i + 1) {
                    Some((_, n)) if !n.is_empty() => format!("{ty} {n}"),
                    _ => ty,
                }
            })
            .collect();
        format!("   at {}.{}({})", self.ts.ty(owner).name, md.name, params.join(", "))
    }

    pub(crate) fn format_trace(&mut self, frames: &[TraceFrame]) -> String {
        let mut out = String::new();
        for f in frames {
            if f.method.is_some_and(|m| self.stack_trace_hidden(m)) {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            match f.method {
                Some(m) => out.push_str(&self.frame_line(m)),
                None => out.push_str("--- End of stack trace from previous location ---"),
            }
        }
        out
    }

    // ---- the extension ops --------------------------------------------------------------------

    pub(crate) fn eh_ext(&mut self, th: &mut VmThread, cx: ExtCtx<'_, Runtime>) -> R<ExtFlow<Value>> {
        let i = cx.insn;
        let a = cx.base + i.a();
        match i.opcode() {
            extops::THROW => {
                let v = th.slot(a).clone();
                self.eh.thread.continuing = None;
                if v.is_null() {
                    return Err(self.exc(RtExc::NullReference));
                }
                if self.eh.thread.foreign {
                    self.continue_foreign_trace(&v);
                } else {
                    self.reset_trace(&v);
                }
                Err(v)
            }
            extops::RETHROW => {
                let v = th.slot(a).clone();
                self.eh.thread.continuing = None;
                self.push_trace(&v, TraceFrame { method: None, il: 0 });
                Err(v)
            }
            extops::EH_ENTER => self.eh_enter(th, &cx),
            extops::ENDFINALLY => {
                let k = match th.slot(a) {
                    Value::I4(_) if i.c() != 0 => return Ok(ExtFlow::Next),
                    Value::I4(crate::value::W(k)) => *k as usize,
                    Value::I8(enc) => {
                        let v = th.slot(cx.base + i.b()).clone();
                        self.eh.thread.target = if *enc == -1 {
                            Target::Unhandled
                        } else {
                            Target::Handler((*enc >> 20) as usize, (*enc & 0xf_ffff) as usize)
                        };
                        self.eh.thread.continuing = Some(v.identity());
                        return Err(v);
                    }
                    _ => return Err(self.exc(RtExc::InvalidProgram("bad finally continuation".into()))),
                };
                let tables = &cx.proto.data.eh;
                match tables.conts.get(i.aux as usize).and_then(|c| c.get(k)) {
                    Some(&pc) => Ok(ExtFlow::Jump(pc)),
                    None => Err(self.exc(RtExc::InvalidProgram("bad finally continuation".into()))),
                }
            }
            extops::ENDFILTER => {
                let n = i.aux as usize;
                if let Some(&parent) = self.eh.thread.filter_frames.last() {
                    let vals: Vec<Value> = (0..n).map(|k| th.slot(cx.base + k).clone()).collect();
                    for (dst, v) in th.window_mut(parent, parent + n).iter_mut().zip(vals) {
                        *dst = v;
                    }
                }
                Ok(ExtFlow::Next)
            }
            op => Err(self.vm_error_bad(op)),
        }
    }

    fn vm_error_bad(&mut self, op: u8) -> Value {
        self.exc(RtExc::InvalidProgram(format!("unknown extension opcode {op}")))
    }

    fn eh_enter(&mut self, th: &mut VmThread, cx: &ExtCtx<'_, Runtime>) -> R<ExtFlow<Value>> {
        let region_idx = cx.insn.aux as usize;
        let region = &cx.proto.data.eh.regions[region_idx];
        let base = cx.base;
        let exc = th.slot(base + region.exc_reg as usize).clone();
        let hidx = th.handler_stack().len();
        let id = exc.identity();
        let continuing = id != 0 && self.eh.thread.continuing.take() == Some(id);
        if !continuing {
            self.eh.thread.target = match self.find_catcher(th, &exc, Some(region_idx)) {
                Some((h, c)) => Target::Handler(h, c),
                None => Target::Unhandled,
            };
        }
        let selected = match self.eh.thread.target {
            Target::Handler(h, c) if h == hidx => Some(c),
            Target::Handler(..) => region.clauses.iter().position(|c| matches!(c.kind, EhKind::Finally | EhKind::Fault)),
            // Synchronized entries must release their lock, and the class
            // guard catches exceptions escaping a .cctor outside its IL
            // handler stack. Both boundaries must run exceptional cleanup.
            Target::Unhandled if cx.proto.data.eh.transparent_adapter || self.in_class_initializer() =>
                region.clauses.iter().position(|c| matches!(c.kind, EhKind::Finally | EhKind::Fault)),
            _ => None,
        };
        match selected {
            Some(c) => {
                let clause = &region.clauses[c];
                match clause.kind {
                    EhKind::Catch(_) | EhKind::Filter { .. } => {
                        self.eh.thread.target = Target::None;
                        th.set_slot(base + region.stack_reg as usize, exc);
                    }
                    EhKind::Finally | EhKind::Fault => {
                        let continuation = match self.eh.thread.target {
                            Target::Handler(h, c) => ((h as i64) << 20) | c as i64,
                            Target::Unhandled => -1,
                            Target::None => unreachable!("a finally needs an active exception search"),
                        };
                        th.set_slot(base + clause.cont_reg as usize, Value::I8(continuation));
                    }
                }
                Ok(ExtFlow::Jump(clause.entry_pc))
            }
            None => {
                self.eh.thread.continuing = Some(id);
                Err(exc)
            }
        }
    }

    // ---- the first pass -----------------------------------------------------------------------

    /// The regions whose handlers a throw reaches, innermost first. `current` is the region of
    /// the stub that is running (its handler is already popped).
    fn candidates(&self, th: &VmThread, current: Option<usize>) -> Vec<Candidate> {
        let frames: Vec<_> = th.frames().collect();
        let hs = th.handler_stack();
        let mut out = Vec::new();
        if let (Some(r), Some(f)) = (current, frames.first()) {
            out.push(Candidate { proto: f.closure.proto.clone(), base: f.base, hidx: hs.len(), region: r });
        }
        let mut fi = 0;
        for hi in (0..hs.len()).rev() {
            while fi + 1 < frames.len() && frames[fi].handlers > hi {
                fi += 1;
            }
            let Some(f) = frames.get(fi) else { break };
            let pos = f.closure.proto.data.eh.regions.iter().position(|r| r.stub_pc == hs[hi].catch_pc);
            if let Some(region) = pos {
                out.push(Candidate { proto: f.closure.proto.clone(), base: f.base, hidx: hi, region });
            }
        }
        out
    }

    /// The first clause that catches `exc`: `(handler stack index, clause index)`.
    fn find_catcher(&mut self, th: &mut VmThread, exc: &Value, current: Option<usize>) -> Option<(usize, usize)> {
        for cand in self.candidates(th, current) {
            let region = &cand.proto.data.eh.regions[cand.region];
            for (ci, clause) in region.clauses.iter().enumerate() {
                let hit = match &clause.kind {
                    // Exception matching walks base classes, not implemented interfaces.
                    EhKind::Catch(t) => !matches!(self.ts.ty(*t).kind, crate::types::TypeKind::Interface) && self.is_instance(exc, *t),
                    EhKind::Filter { func, nregs } => self.run_filter(th, exc, func, cand.base, *nregs),
                    EhKind::Finally | EhKind::Fault => false,
                };
                if hit {
                    return Some((cand.hidx, ci));
                }
            }
        }
        None
    }

    fn run_filter(&mut self, th: &mut VmThread, exc: &Value, func: &Value, base: usize, nregs: usize) -> bool {
        let mut args: Vec<Value> = (0..nregs).map(|k| th.slot(base + k).clone()).collect();
        args.push(exc.clone());
        let (continuing, target) = (self.eh.thread.continuing, self.eh.thread.target);
        self.eh.thread.filter_frames.push(base);
        let r = call1(self, th, func.clone(), &args);
        self.eh.thread.filter_frames.pop();
        self.eh.thread.continuing = continuing;
        self.eh.thread.target = target;
        matches!(r, Ok(v) if v.as_integer().is_some_and(|x| x != 0))
    }

    /// `Lang::throw_event`: whether the debugger sees this throw, and whether nothing catches it.
    pub(crate) fn debugger_throw(&mut self, th: &VmThread, exc: &Value) -> Option<bool> {
        if self.eh.thread.continuing.is_some_and(|id| id == exc.identity()) {
            return None;
        }
        let mut caught = false;
        for cand in self.candidates(th, None) {
            for c in &cand.proto.data.eh.regions[cand.region].clauses {
                caught |= match &c.kind {
                    EhKind::Catch(t) => !matches!(self.ts.ty(*t).kind, crate::types::TypeKind::Interface) && self.is_instance(exc, *t),
                    EhKind::Filter { .. } => true,
                    _ => false,
                };
            }
        }
        Some(!caught)
    }

    // ---- unhandled exceptions -----------------------------------------------------------------

    pub(crate) fn is_stack_overflow(&self, v: &Value) -> bool {
        Self::obj_type(v).is_some_and(|t| UNCATCHABLE.with(|c| c.get()[0] == t.0))
    }

    /// The most derived instance method `name` with no parameters of `t` or its bases.
    fn find_instance_method(&mut self, t: TypeId, name: &str) -> Option<MethodId> {
        let mut cur = Some(t);
        while let Some(c) = cur {
            for m in self.ts.ty(c).methods.clone() {
                let md = self.ts.method(m);
                if md.name == name && !md.is_static() && md.sig().params.is_empty() {
                    return Some(m);
                }
            }
            cur = self.ts.base_of(c);
        }
        None
    }

    fn call_instance_string(&mut self, v: &Value, name: &str) -> Option<String> {
        let t = Self::obj_type(v)?;
        let m = self.find_instance_method(t, name)?;
        let f = self.method_value(m);
        let th = self.th;
        let mark = self.frame_stack_mark();
        // SAFETY: the thread that ran the throw is idle while the report is built.
        let r = call1(self, unsafe { &mut *th }, f, std::slice::from_ref(v));
        if r.is_err() {
            self.frame_stack_restore(mark);
        }
        r.ok().and_then(|s| text_value(&s))
    }

    /// `Type: message` of an exception object without running managed code.
    fn exception_summary(&mut self, v: &Value) -> String {
        let name = Self::obj_type(v).map(|t| self.ts.ty(t).name.to_string()).unwrap_or_default();
        let message = match self.exc_layout().and_then(|l| text_value(&Self::get_slot(v, l.message))) {
            Some(s) => s,
            None => format!("Exception of type '{name}' was thrown."),
        };
        format!("{name}: {message}")
    }

    /// How a debugger shows a value: exceptions as `Type: message`, other objects by type.
    pub fn debug_text(&mut self, v: &Value) -> String {
        let Some(ty) = Self::obj_type(v) else { return format!("{v:?}") };
        match self.exc_layout() {
            Some(l) if self.ts.is_assignable(ty, l.ty) => self.exception_summary(v),
            _ => self.ts.ty(ty).name.to_string(),
        }
    }

    /// `Exception.ToString()` as managed code computes it, or a rendering of the same shape
    /// (`Type: message`, inner exception, stack trace) when that cannot run.
    pub(crate) fn exception_text(&mut self, v: &Value) -> String {
        let Value::Obj(_) = v else {
            return match v {
                Value::Str(s) => s.as_str().to_string(),
                other => format!("{other:?}"),
            };
        };
        if let Some(s) = self.call_instance_string(v, "ToString") {
            return s;
        }
        let mut s = self.exception_summary(v);
        let frames = self.trace_frames(v);
        if !frames.is_empty() {
            s.push('\n');
            s.push_str(&self.format_trace(&frames));
        }
        s
    }

    /// What CoreCLR prints to stderr when `e` leaves the entry point.
    pub fn unhandled_text(&mut self, e: &Value) -> String {
        if self.is_stack_overflow(e) {
            let frames = self.trace_frames(e);
            let mut s = String::from("Stack overflow.");
            let shown: Vec<TraceFrame> = frames.into_iter().take(8).collect();
            if !shown.is_empty() {
                s.push('\n');
                s.push_str(&self.format_trace(&shown));
            }
            return s;
        }
        format!("Unhandled exception. {}", self.exception_text(e))
    }
}

struct Candidate {
    proto: Rc<Proto<Runtime>>,
    base: usize,
    hidx: usize,
    region: usize,
}
