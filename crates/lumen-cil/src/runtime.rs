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

/// Exceptions the runtime itself raises. P1-3 turns each into an instance of the matching
/// `System.*Exception` class; until then they travel as a string value naming the type.
#[derive(Clone, Debug)]
pub enum RtExc {
    DivideByZero,
    Overflow,
    NullReference,
    InvalidProgram(String),
    StackOverflow,
    Internal(String),
    /// `castclass` / `unbox.any` on an object of another type; the message names both types.
    InvalidCast(String),
    IndexOutOfRange,
    /// `stelem.ref` of an object the array's element type does not accept.
    ArrayTypeMismatch,
    OutOfMemory,
    /// The `.cctor` of the named type threw (or threw earlier).
    TypeInitialization(String),
}

impl RtExc {
    pub fn type_name(&self) -> &'static str {
        match self {
            RtExc::DivideByZero => "System.DivideByZeroException",
            RtExc::Overflow => "System.OverflowException",
            RtExc::NullReference => "System.NullReferenceException",
            RtExc::InvalidProgram(_) => "System.InvalidProgramException",
            RtExc::StackOverflow => "System.StackOverflowException",
            RtExc::Internal(_) => "System.ExecutionEngineException",
            RtExc::InvalidCast(_) => "System.InvalidCastException",
            RtExc::IndexOutOfRange => "System.IndexOutOfRangeException",
            RtExc::ArrayTypeMismatch => "System.ArrayTypeMismatchException",
            RtExc::OutOfMemory => "System.OutOfMemoryException",
            RtExc::TypeInitialization(_) => "System.TypeInitializationException",
        }
    }

    pub fn message(&self) -> String {
        match self {
            RtExc::DivideByZero => "Attempted to divide by zero.".into(),
            RtExc::Overflow => "Arithmetic operation resulted in an overflow.".into(),
            RtExc::NullReference => "Object reference not set to an instance of an object.".into(),
            RtExc::InvalidProgram(m) | RtExc::Internal(m) | RtExc::InvalidCast(m) => m.clone(),
            RtExc::StackOverflow => "Stack overflow.".into(),
            RtExc::IndexOutOfRange => "Index was outside the bounds of the array.".into(),
            RtExc::ArrayTypeMismatch => "Attempted to access an element as a type incompatible with the array.".into(),
            RtExc::OutOfMemory => "Array dimensions exceeded supported range.".into(),
            RtExc::TypeInitialization(t) => format!("The type initializer for '{t}' threw an exception."),
        }
    }
}

enum Out {
    Stdout(std::io::BufWriter<std::io::Stdout>),
    Custom(Box<dyn FnMut(&str)>),
}

pub struct Runtime {
    pub ts: TypeSystem,
    pub objs: crate::objects::ObjRt,
    funcs: Vec<Option<Value>>,
    icalls: HashMap<String, Value>,
    out: Out,
    pub err_output: Box<dyn FnMut(&str)>,
    /// The thread the loop runs on now.
    pub(crate) th: *mut VmThread,
    main_th: *mut VmThread,
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    pub dl: crate::delegates::State,
    pub asy: crate::async_rt::State,
}

impl Runtime {
    pub fn new(universe: Universe) -> Runtime {
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_DEPTH);
        let main = Box::into_raw(main);
        Runtime {
            ts: TypeSystem::new(universe),
            objs: Default::default(),
            funcs: Vec::new(),
            icalls: HashMap::new(),
            out: Out::Stdout(std::io::BufWriter::with_capacity(1 << 16, std::io::stdout())),
            err_output: Box::new(|s| eprint!("{s}")),
            th: main,
            main_th: main,
            debug: Default::default(),
            dl: Default::default(),
            asy: Default::default(),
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

    /// The runtime error as a thrown value.
    pub fn exc(&mut self, e: RtExc) -> Value {
        Value::string(format!("{}: {}", e.type_name(), e.message()))
    }

    // ---- method values ------------------------------------------------------------------------

    /// The callable value of a method (created on first use; a managed method translates when
    /// first called).
    pub fn method_value(&mut self, m: MethodId) -> Value {
        if let Some(Some(v)) = self.funcs.get(m.0 as usize) {
            return v.clone();
        }
        let md = self.ts.method(m);
        let (imp, name) = (md.imp, self.ts.method_name(m));
        let in_corelib = self.ts.universe.get(md.asm).name == crate::types::CORELIB;
        let key = (imp == MethodImpl::Internal || in_corelib)
            .then(|| format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig.short_params()));
        let native = key.as_deref().and_then(|k| self.icall_value(k).or_else(|| self.replacement_value(k)));
        let v = match (imp, native) {
            (_, Some(v)) => v,
            (MethodImpl::Internal, None) => self.missing_native(&name),
            _ => match self.replaced_value(m) {
                Some(v) => v,
                None => Value::Func(alloc(NO_TYPE, ObjData::Method(MethodFn { method: m, closure: OnceCell::new(), body: false }))),
            },
        };
        if self.funcs.len() <= m.0 as usize {
            self.funcs.resize(m.0 as usize + 1, None);
        }
        self.funcs[m.0 as usize] = Some(v.clone());
        v
    }

    /// A native that stands in for the managed or virtual method `key`: the base library methods
    /// whose managed bodies depend on reflection and runtime caches.
    fn replacement_value(&mut self, key: &str) -> Option<Value> {
        let f = crate::corelib::replacement(key)?;
        Some(Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: key.into() }))))
    }

    /// The native that stands in for a method the runtime implements or replaces: delegate
    /// members.
    fn replaced_value(&mut self, m: MethodId) -> Option<Value> {
        if let Some(v) = crate::delegates::runtime_method(self, m) {
            return Some(v);
        }
        let md = self.ts.method(m);
        let key = format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig.short_params());
        let f = crate::delegates::replacement(&key)?;
        Some(Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: key.into() }))))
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

    pub(crate) fn build_closure(&mut self, th: &mut VmThread, m: MethodId, body: bool) -> Result<Closure<Runtime>, Value> {
        let md = self.ts.method(m);
        let owner = md.owner;
        // A type without `beforefieldinit` initialises at its first static method call or
        // constructor; a `beforefieldinit` type at its first static field access (the field ops).
        if (md.is_static() || md.is_ctor()) && !self.ts.ty(owner).obj.before_field_init {
            self.ensure_class_init(th, owner)?;
        }
        let built = if !body && crate::async_rt::is_async(self, m) { crate::async_rt::thunk(self, m) } else { crate::translate::translate(self, m) };
        match built {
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
        match ty.init.get() {
            InitState::Pending => {}
            InitState::Failed => {
                let name = ty.name.to_string();
                return Err(self.exc(RtExc::TypeInitialization(name)));
            }
            _ => return Ok(()),
        }
        let Some(cctor) = ty.cctor else {
            ty.init.set(InitState::Done);
            return Ok(());
        };
        ty.init.set(InitState::Running);
        let f = self.method_value(cctor);
        let r = lumen_vm::bytecode::call1(self, th, f, &[]);
        self.ts.ty(t).init.set(if r.is_ok() { InitState::Done } else { InitState::Failed });
        match r {
            Ok(_) => Ok(()),
            Err(inner) => {
                let name = self.ts.ty(t).name.to_string();
                if std::env::var_os("LUMEN_CIL_DEBUG").is_some() {
                    eprintln!("[cctor of {name} failed: {inner:?}]");
                }
                Err(self.exc(RtExc::TypeInitialization(name)))
            }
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
                self.err(&format!("Unhandled exception. {msg}\n"));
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
        let token = a.entry_point().ok_or("the assembly has no entry point")?;
        if token.table() != Some(cildec::TableId::MethodDef) {
            return Err("unsupported entry point".into());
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
            Err(e) => Err(match &e {
                Value::Str(s) => s.as_str().to_string(),
                other => format!("{other:?}"),
            }),
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: the main thread was boxed by `new` and is not running.
        unsafe { drop(Box::from_raw(self.main_th)) };
    }
}
