//! The runtime state natives and the dispatch loop's slow paths run against: the type system,
//! method and internal-call values, output, class initialisation, and the entry point. The
//! runtime is also the dispatch loop's language (`lang`).

use std::cell::OnceCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use lumen_vm::bytecode::{Closure, DEFAULT_MAX_DEPTH};

use crate::heap::{alloc, MethodFn, NativeFn, ObjData, NO_TYPE};
use crate::metadata::{AsmId, Universe};
use crate::types::{InitState, MethodId, MethodImpl, TypeId, TypeSystem};
use crate::value::Value;

pub type VmThread = lumen_vm::bytecode::Thread<Runtime>;

/// The most nested calls before a stack overflow is raised.
pub const MAX_DEPTH: u32 = DEFAULT_MAX_DEPTH;

/// Exceptions the runtime itself raises; `Runtime::exc` (`exceptions.rs`) turns each into an
/// instance of the matching `System.*Exception` class.
#[derive(Clone, Debug)]
pub enum RtExc {
    DivideByZero,
    Overflow,
    NullReference,
    IndexOutOfRange,
    /// `InvalidCastException` with CoreCLR's message (`Unable to cast object of type 'A' to type 'B'.`).
    InvalidCast(String),
    ArrayTypeMismatch,
    OutOfMemory,
    InvalidProgram(String),
    StackOverflow,
    Internal(String),
    /// Any other exception of CoreLib by full type name.
    Other { type_name: &'static str, message: String },
}

impl RtExc {
    pub fn invalid_cast(from: &str, to: &str) -> RtExc {
        RtExc::InvalidCast(format!("Unable to cast object of type '{from}' to type '{to}'."))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            RtExc::DivideByZero => "System.DivideByZeroException",
            RtExc::Overflow => "System.OverflowException",
            RtExc::NullReference => "System.NullReferenceException",
            RtExc::IndexOutOfRange => "System.IndexOutOfRangeException",
            RtExc::InvalidCast(_) => "System.InvalidCastException",
            RtExc::ArrayTypeMismatch => "System.ArrayTypeMismatchException",
            RtExc::OutOfMemory => "System.OutOfMemoryException",
            RtExc::InvalidProgram(_) => "System.InvalidProgramException",
            RtExc::StackOverflow => "System.StackOverflowException",
            RtExc::Internal(_) => "System.ExecutionEngineException",
            RtExc::Other { type_name, .. } => type_name,
        }
    }

    pub fn message(&self) -> String {
        match self {
            RtExc::DivideByZero => "Attempted to divide by zero.".into(),
            RtExc::Overflow => "Arithmetic operation resulted in an overflow.".into(),
            RtExc::NullReference => "Object reference not set to an instance of an object.".into(),
            RtExc::IndexOutOfRange => "Index was outside the bounds of the array.".into(),
            RtExc::ArrayTypeMismatch => "Attempted to access an element as a type incompatible with the array.".into(),
            RtExc::OutOfMemory => "Insufficient memory to continue the execution of the program.".into(),
            RtExc::InvalidProgram(m) | RtExc::Internal(m) | RtExc::InvalidCast(m) => m.clone(),
            RtExc::Other { message, .. } => message.clone(),
            RtExc::StackOverflow => "Stack overflow.".into(),
        }
    }
}

enum Out {
    Stdout(std::io::BufWriter<std::io::Stdout>),
    Custom(Box<dyn FnMut(&str)>),
}

pub struct Runtime {
    pub ts: TypeSystem,
    funcs: HashMap<MethodId, Value>,
    icalls: HashMap<String, Value>,
    out: Out,
    pub err_output: Box<dyn FnMut(&str)>,
    /// The thread the loop runs on now.
    pub(crate) th: *mut VmThread,
    main_th: *mut VmThread,
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    pub(crate) eh: crate::exceptions::EhState,
}

impl Runtime {
    pub fn new(universe: Universe) -> Runtime {
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_DEPTH);
        let main = Box::into_raw(main);
        Runtime {
            ts: TypeSystem::new(universe),
            funcs: HashMap::new(),
            icalls: HashMap::new(),
            out: Out::Stdout(std::io::BufWriter::with_capacity(1 << 16, std::io::stdout())),
            err_output: Box::new(|s| eprint!("{s}")),
            th: main,
            main_th: main,
            debug: Default::default(),
            eh: Default::default(),
        }
    }

    /// Send `Console.Write` text (no newline added) to `f` instead of stdout.
    pub fn capture_output(&mut self, f: Box<dyn FnMut(&str)>) {
        self.out = Out::Custom(f);
    }

    pub fn write_out(&mut self, s: &str) {
        match &mut self.out {
            Out::Stdout(w) => {
                let _ = w.write_all(s.as_bytes());
            }
            Out::Custom(f) => f(s),
        }
    }

    /// The thread natives run on.
    pub fn thread(&mut self) -> &mut VmThread {
        // SAFETY: `th` points at the main thread or a coroutine thread being run.
        unsafe { &mut *self.th }
    }

    // ---- method values ------------------------------------------------------------------------

    /// The callable value of a method (created on first use; a managed method translates when
    /// first called).
    pub fn method_value(&mut self, m: MethodId) -> Value {
        if let Some(v) = self.funcs.get(&m) {
            return v.clone();
        }
        let md = self.ts.method(m);
        let (imp, name) = (md.imp, self.ts.method_name(m));
        let v = match imp {
            MethodImpl::Internal => {
                let key = format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig.short_params());
                match self.icall_value(&key) {
                    Some(v) => v,
                    None => self.missing_native(&name),
                }
            }
            _ => match self.managed_override(m) {
                Some(v) => v,
                None => Value::Func(alloc(NO_TYPE, ObjData::Method(MethodFn { method: m, closure: OnceCell::new() }))),
            },
        };
        self.funcs.insert(m, v.clone());
        v
    }

    fn missing_native(&mut self, name: &str) -> Value {
        fn missing(rt: &mut Runtime, _: &[Value]) -> Result<Value, Value> {
            Err(rt.exc(RtExc::Internal("missing internal call".into())))
        }
        Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f: missing, name: name.into() })))
    }

    /// The native for the internal-call table entry `key`.
    pub fn icall_value(&mut self, key: &str) -> Option<Value> {
        if let Some(v) = self.icalls.get(key) {
            return Some(v.clone());
        }
        let f = crate::corelib::lookup(key)?;
        let v = Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: key.into() })));
        self.icalls.insert(key.to_string(), v.clone());
        Some(v)
    }

    pub(crate) fn build_closure(&mut self, th: &mut VmThread, m: MethodId) -> Result<Closure<Runtime>, Value> {
        let owner = self.ts.method(m).owner;
        self.ensure_class_init(th, owner)?;
        match crate::translate::translate(self, m) {
            Ok(p) => {
                if std::env::var_os("LUMEN_CIL_DISASM").is_some() {
                    eprintln!("== {}\n{}", self.ts.method_name(m), p.disassemble());
                }
                Ok(Closure { proto: std::rc::Rc::new(p), upvals: Box::new([]) })
            }
            Err(e) => {
                let name = self.ts.method_name(m);
                Err(self.exc(RtExc::InvalidProgram(format!("cannot run {name}: {e}"))))
            }
        }
    }

    // ---- class initialisation -----------------------------------------------------------------

    /// Run `t`'s `.cctor` when it is pending. A type whose initialiser is already running (on this
    /// thread) is used as it stands, as the CLI specifies for re-entrant accesses.
    pub fn ensure_class_init(&mut self, th: &mut VmThread, t: TypeId) -> Result<(), Value> {
        let ty = self.ts.ty(t);
        if ty.init.get() != InitState::Pending {
            return Ok(());
        }
        let Some(cctor) = ty.cctor else {
            ty.init.set(InitState::Done);
            return Ok(());
        };
        if let Some(e) = self.eh.failed_init.get(&t) {
            return Err(e.clone());
        }
        ty.init.set(InitState::Running);
        let f = self.method_value(cctor);
        match lumen_vm::bytecode::call1(self, th, f, &[]) {
            Ok(_) => {
                self.ts.ty(t).init.set(InitState::Done);
                Ok(())
            }
            Err(e) => Err(self.type_init_failure(t, e)),
        }
    }

    // ---- entry point --------------------------------------------------------------------------

    /// Load the assembly at `path` and run its entry point. Returns the process exit code.
    pub fn run_assembly(&mut self, path: &Path) -> i32 {
        self.ts.universe.configure_for(path);
        let id = match self.ts.universe.load_file(path) {
            Ok(id) => id,
            Err(e) => {
                self.err(&format!("lumen-cil: {e}\n"));
                return 1;
            }
        };
        match self.run_entry(id) {
            Ok(code) => code,
            Err(msg) => {
                self.flush();
                self.err(&format!("{msg}\n"));
                134
            }
        }
    }

    fn err(&mut self, s: &str) {
        (self.err_output)(s);
    }

    pub fn flush(&mut self) {
        if let Out::Stdout(w) = &mut self.out {
            let _ = w.flush();
        }
    }

    pub fn run_entry(&mut self, asm: AsmId) -> Result<i32, String> {
        let a = self.ts.universe.get(asm).clone();
        let token = a.entry_point().ok_or("lumen-cil: the assembly has no entry point")?;
        if token.table() != Some(cildec::TableId::MethodDef) {
            return Err("lumen-cil: unsupported entry point".into());
        }
        let m = self.ts.method_from_def(asm, token.rid())?;
        let f = self.method_value(m);
        let takes_args = !self.ts.method(m).sig.params.is_empty();
        let returns = self.ts.method(m).sig.returns_value();
        let args: Vec<Value> = if takes_args { vec![Value::Null] } else { Vec::new() };
        let th = self.th;
        // SAFETY: the main thread outlives the call and nothing else holds a reference to it.
        let r = lumen_vm::bytecode::call1(self, unsafe { &mut *th }, f, &args);
        self.flush();
        match r {
            Ok(v) => Ok(if returns { v.as_i4().unwrap_or(0) } else { 0 }),
            Err(e) => {
                let text = self.unhandled_text(&e);
                self.flush();
                Err(text)
            }
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: the main thread was boxed by `new` and is not running.
        unsafe { drop(Box::from_raw(self.main_th)) };
    }
}
