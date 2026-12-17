//! The runtime state natives and the dispatch loop's slow paths run against: the type system,
//! method and internal-call values, output, class initialisation, and the entry point. The
//! runtime is also the dispatch loop's language (`lang`).

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

use lumen_vm::bytecode::{Closure, DEFAULT_MAX_DEPTH};

use crate::heap::{alloc, MethodFn, NativeFn, ObjData, NO_TYPE};
use crate::metadata::{AsmId, Universe};
use crate::types::{MethodDesc, MethodId, MethodImpl, TypeId, TypeSystem};
use crate::value::Value;

/// A method the embedding host implements.
pub type HostFn = Rc<dyn Fn(&mut Runtime, &[Value]) -> Result<Value, Value>>;
type HostBinder = Rc<dyn Fn(&MethodDesc) -> Option<HostFn>>;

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
    Other { type_name: String, message: String },
    /// The `.cctor` of the named type threw (or threw earlier).
    TypeInitialization(String),
    /// The host stopped the run ([`Runtime::set_interrupt`]): `ThreadAbortException`, which no
    /// handler catches.
    Interrupted,
}

impl RtExc {
    pub fn invalid_cast(from: &str, to: &str) -> RtExc {
        RtExc::InvalidCast(format!("Unable to cast object of type '{from}' to type '{to}'."))
    }

    pub fn type_name(&self) -> &str {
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
            RtExc::TypeInitialization(_) => "System.TypeInitializationException",
            RtExc::Interrupted => "System.Threading.ThreadAbortException",
        }
    }

    pub fn message(&self) -> String {
        match self {
            RtExc::DivideByZero => "Attempted to divide by zero.".into(),
            RtExc::Overflow => "Arithmetic operation resulted in an overflow.".into(),
            RtExc::NullReference => "Object reference not set to an instance of an object.".into(),
            RtExc::InvalidProgram(m) | RtExc::Internal(m) | RtExc::InvalidCast(m) => m.clone(),
            RtExc::Other { message, .. } => message.clone(),
            RtExc::StackOverflow => "Stack overflow.".into(),
            RtExc::IndexOutOfRange => "Index was outside the bounds of the array.".into(),
            RtExc::ArrayTypeMismatch => "Attempted to access an element as a type incompatible with the array.".into(),
            RtExc::OutOfMemory => "Array dimensions exceeded supported range.".into(),
            RtExc::TypeInitialization(t) => format!("The type initializer for '{t}' threw an exception."),
            RtExc::Interrupted => "Thread was being aborted.".into(),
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
    /// The type whose methods the host implements ([`Runtime::bind_type`]).
    host: Option<(TypeId, HostBinder)>,
    icalls: HashMap<String, Value>,
    out: Out,
    pending_out: Vec<u8>,
    pub err_output: Box<dyn FnMut(&str)>,
    /// The thread the loop runs on now.
    pub(crate) th: *mut VmThread,
    main_th: *mut VmThread,
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    pub(crate) eh: crate::exceptions::EhState,
    /// The native being called (its name outlives the call: the function value is on the stack).
    pub(crate) native_name: *const str,
    pub(crate) trace_natives: bool,
    pub dl: crate::delegates::State,
    pub asy: crate::async_rt::State,
    pub vt: crate::valuetypes::State,
    pub pinv: crate::pinvoke::State,
    pub(crate) image: crate::image::State,
    pub(crate) threads: crate::corelib::natives::threading::Threads,
    pub(crate) finalizers: crate::finalizers::Finalizers,
    pub(crate) assemblies: crate::corelib::natives::assembly::Assemblies,
    pub(crate) globalization: crate::corelib::bootstrap::Globalization,
    interrupt: Option<lumen_common::limits::InterruptHandle>,
    /// The arguments `Main(string[] args)` receives.
    pub args: Vec<String>,
}

impl Runtime {
    pub fn new(universe: Universe) -> Runtime {
        crate::exceptions::forget_uncatchable();
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_DEPTH);
        let main = Box::into_raw(main);
        Runtime {
            ts: TypeSystem::new(universe),
            objs: Default::default(),
            funcs: Vec::new(),
            host: None,
            icalls: HashMap::new(),
            out: Out::Stdout(std::io::BufWriter::with_capacity(1 << 16, std::io::stdout())),
            pending_out: Vec::new(),
            err_output: Box::new(|s| eprint!("{s}")),
            th: main,
            main_th: main,
            debug: Default::default(),
            eh: Default::default(),
            native_name: "" as *const str,
            trace_natives: std::env::var_os("LUMEN_CIL_TRACE_NATIVES").is_some(),
            dl: Default::default(),
            asy: Default::default(),
            vt: Default::default(),
            pinv: Default::default(),
            image: Default::default(),
            threads: Default::default(),
            finalizers: Default::default(),
            assemblies: Default::default(),
            globalization: Default::default(),
            interrupt: None,
            args: Vec::new(),
        }
    }

    /// Stop the running program when `handle` is interrupted (from any thread): the next
    /// safepoint (loop backedges, method entries, waits and sleeps) throws a
    /// `ThreadAbortException` that no `catch`, filter or `finally` sees, so the whole managed
    /// stack unwinds; while the flag stays set every later safepoint throws it again.
    /// [`Runtime::run_assembly`] then returns 134 without printing the exception (the host
    /// reports its interrupt).
    pub fn set_interrupt(&mut self, handle: lumen_common::limits::InterruptHandle) {
        self.interrupt = Some(handle);
    }

    pub fn interrupt_handle(&self) -> Option<lumen_common::limits::InterruptHandle> {
        self.interrupt.clone()
    }

    /// Whether the interrupt handle is set and raised.
    #[inline]
    pub fn interrupted(&self) -> bool {
        self.interrupt.as_ref().is_some_and(|h| h.is_interrupted())
    }

    /// The safepoint poll.
    #[inline]
    pub fn poll_interrupt(&mut self) -> Result<(), Value> {
        if self.interrupted() || self.eh.worker_failure.is_some() {
            return Err(self.exc(RtExc::Interrupted));
        }
        Ok(())
    }

    /// Sleep until `end` in short slices, so an interrupt ends the wait.
    pub(crate) fn sleep_until(&mut self, end: std::time::Instant) -> Result<(), Value> {
        loop {
            self.poll_interrupt()?;
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(20)));
        }
    }

    /// Send `Console.Write` text (no newline added) to `f` instead of stdout.
    pub fn capture_output(&mut self, f: Box<dyn FnMut(&str)>) {
        self.out = Out::Custom(f);
    }

    pub fn write_out(&mut self, s: &str) {
        self.write_out_bytes(s.as_bytes());
    }

    /// Write raw output bytes (what a `write(2)` to the console does). A UTF-8 sequence split
    /// across two writes is held back for a captured sink until its end arrives.
    pub fn write_out_bytes(&mut self, b: &[u8]) {
        match &mut self.out {
            Out::Stdout(w) => {
                let _ = w.write_all(b);
            }
            Out::Custom(f) => {
                self.pending_out.extend_from_slice(b);
                let keep = incomplete_utf8_tail(&self.pending_out);
                let end = self.pending_out.len() - keep;
                if end > 0 {
                    f(&String::from_utf8_lossy(&self.pending_out[..end]));
                    self.pending_out.drain(..end);
                }
            }
        }
    }

    /// The thread natives run on.
    pub fn thread(&mut self) -> &mut VmThread {
        // SAFETY: `th` points at the main thread or a coroutine thread being run.
        unsafe { &mut *self.th }
    }

    // ---- method values ------------------------------------------------------------------------

    /// Bind an embedding host implementation, replacing what callers reached until now.
    pub fn bind_method(&mut self, m: MethodId, f: impl Fn(&mut Runtime, &[Value]) -> Result<Value, Value> + 'static) {
        self.cache_method(m, Value::Obj(alloc(NO_TYPE, ObjData::Op(Rc::new(f)))));
    }

    fn cache_method(&mut self, m: MethodId, v: Value) {
        let index = m.0 as usize;
        if self.funcs.len() <= index {
            self.funcs.resize(index + 1, None);
        }
        self.funcs[index] = Some(v);
    }

    /// Let the embedding host implement methods of type `t`, before any caller has been
    /// translated: `bind` gives the implementation of a method when the method is first used, or
    /// `None` to keep its IL.
    pub fn bind_type(&mut self, t: TypeId, bind: impl Fn(&MethodDesc) -> Option<HostFn> + 'static) {
        self.host = Some((t, Rc::new(bind)));
    }

    fn host_value(&self, m: MethodId) -> Option<Value> {
        let (t, bind) = self.host.as_ref()?;
        let md = self.ts.method(m);
        let f = if md.owner == *t { bind(md)? } else { return None };
        Some(Value::Obj(alloc(NO_TYPE, ObjData::Op(f))))
    }

    #[inline]
    pub(crate) fn cached_method(&self, m: MethodId) -> Option<&Value> {
        self.funcs.get(m.0 as usize)?.as_ref()
    }

    /// The callable value of a method (created on first use; a managed method translates when
    /// first called).
    pub fn method_value(&mut self, m: MethodId) -> Value {
        if let Some(v) = self.cached_method(m) {
            return v.clone();
        }
        let v = self.host_value(m).unwrap_or_else(|| self.new_method_value(m));
        self.cache_method(m, v.clone());
        v
    }

    fn new_method_value(&mut self, m: MethodId) -> Value {
        match self.ts.method(m).imp {
            // Some CoreLib versions expose the object-header slow path
            // as an internal call, others as IL. Both use monitor_thunk.
            MethodImpl::Internal if self.is_monitor_method(m) => {
                Value::Func(alloc(NO_TYPE, ObjData::Method(MethodFn::new(m, false))))
            }
            MethodImpl::Internal => match crate::pinvoke::method_value(self, m).or_else(|| self.internal_value(m)) {
                Some(v) => v,
                None => {
                    let (native, sig_key, _) = self.ts.icall_keys(m);
                    self.missing_native(&native.unwrap_or(sig_key))
                }
            },
            _ => match self.replaced_value(m) {
                Some(v) => v,
                None => Value::Func(alloc(NO_TYPE, ObjData::Method(MethodFn::new(m, false)))),
            },
        }
    }

    /// The native that stands in for a method the runtime implements or replaces: delegate
    /// members.
    fn replaced_value(&mut self, m: MethodId) -> Option<Value> {
        if let Some(v) = crate::delegates::runtime_method(self, m) {
            return Some(v);
        }
        if let Some(v) = self.il_override(m) {
            return Some(v);
        }
        let md = self.ts.method(m);
        let key = format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig().short_params());
        let f = crate::delegates::replacement(&key).or_else(|| crate::corelib::replacement(&key))?;
        Some(Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: key.into() }))))
    }

    fn missing_native(&mut self, name: &str) -> Value {
        fn missing(rt: &mut Runtime, _: &[Value]) -> Result<Value, Value> {
            // SAFETY: set by `call_native` from the function value being called.
            let name = unsafe { &*rt.native_name };
            Err(rt.exc(RtExc::Internal(format!("missing internal call {name}"))))
        }
        Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f: missing, name: name.into() })))
    }

    /// The native for the override-table entry `key` (`Namespace.Type::name(params)`).
    pub fn icall_value(&mut self, key: &str) -> Option<Value> {
        if let Some(v) = self.icalls.get(key) {
            return Some(v.clone());
        }
        let f = crate::corelib::lookup(key).or_else(|| crate::corelib::natives::find(key))?;
        let v = Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: key.into() })));
        self.icalls.insert(key.to_string(), v.clone());
        Some(v)
    }

    /// The native that replaces a framework method that has IL (an `[Intrinsic]` placeholder, or
    /// a method Lumen runs as a Rust kernel).
    fn il_override(&mut self, m: MethodId) -> Option<Value> {
        let md = self.ts.method(m);
        if !self.ts.is_framework(md.asm) {
            return None;
        }
        let (_, sig_key, _) = self.ts.icall_keys(m);
        let md = self.ts.method(m);
        let short_key = format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig().short_params());
        let f = crate::corelib::natives::override_for(&self.ts.ty(md.owner).name, md.name, &sig_key).or_else(|| crate::corelib::lookup(&short_key))?;
        Some(Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: sig_key.as_str().into() }))))
    }

    /// The native behind an internal call, FCall or P/Invoke of the framework.
    fn internal_value(&mut self, m: MethodId) -> Option<Value> {
        let (native, sig_key, bare) = self.ts.icall_keys(m);
        let cache = native.clone().unwrap_or_else(|| sig_key.clone());
        if let Some(v) = self.icalls.get(&cache) {
            return Some(v.clone());
        }
        let md = self.ts.method(m);
        let short_key = format!("{}::{}{}", self.ts.ty(md.owner).name, md.name, md.sig().short_params());
        let f = crate::corelib::lookup(&sig_key)
            .or_else(|| crate::corelib::natives::find_for(native.as_deref(), &sig_key, &bare))
            .or_else(|| crate::corelib::natives::find_for(None, &short_key, &bare))
            .or_else(|| crate::corelib::lookup(&short_key))?;
        let v = Value::Func(alloc(NO_TYPE, ObjData::Native(NativeFn { f, name: cache.as_str().into() })));
        self.icalls.insert(cache, v.clone());
        Some(v)
    }

    /// Strict static methods and constructors cannot publish a callable
    /// body until the declaring type has published its statics. In
    /// particular, recursive calls from a .cctor get private closures.
    pub(crate) fn method_initializer(&self, m: MethodId) -> Option<TypeId> {
        let md = self.ts.method(m);
        let owner = md.owner;
        ((md.is_static() || md.is_ctor()) && !self.ts.initialises_lazily(owner)
            && self.ts.ty(owner).init.get() != crate::types::InitState::Done).then_some(owner)
    }

    pub(crate) fn build_closure(&mut self, th: &mut VmThread, m: MethodId, body: bool) -> Result<Closure<Runtime>, Value> {
        if let Some(owner) = self.method_initializer(m) {
            self.ensure_class_init(th, owner)?;
        }
        let built = if !body && crate::async_rt::is_async(self, m) {
            crate::async_rt::thunk(self, m).map(|p| (std::rc::Rc::new(p), Vec::new()))
        } else {
            crate::generics::proto_for(self, m)
        };
        match built {
            Ok((p, upvals)) => {
                if std::env::var_os("LUMEN_CIL_DISASM").is_some() {
                    eprintln!("== {}\n{}", self.ts.method_name(m), p.disassemble());
                }
                Ok(Closure { proto: p, upvals: upvals.into() })
            }
            Err(e) => {
                let name = self.ts.method_name(m);
                if std::env::var_os("LUMEN_CIL_TRACE_ERRORS").is_some() {
                    eprintln!("cannot run {name}: {e}");
                }
                if let Some(exc) = crate::translate::managed_error(&e) {
                    return Err(self.exc(exc));
                }
                Err(self.exc(RtExc::InvalidProgram(format!("cannot run {name}: {e}"))))
            }
        }
    }

    // ---- class initialisation -----------------------------------------------------------------

    /// Synchronous access from the main thread or a native callback.
    /// Managed workers can also park and retry the triggering instruction.
    pub fn ensure_class_init(&mut self, th: &mut VmThread, t: TypeId) -> Result<(), Value> {
        if self.ts.ty(t).init.get() == crate::types::InitState::Done {
            return Ok(());
        }
        self.run_class_initializer(th, t)
    }

    /// A shared guard carries status only. Root the guest exception in
    /// the runtime so every waiter observes the original initialization error.
    pub(crate) fn finish_class_init(
        &mut self, t: TypeId, status: Result<lumen_vm::init::Access, u32>, thrown: Option<Value>,
    ) -> Result<(), Value> {
        use lumen_vm::init::Access;
        match status {
            Ok(Access::Partial) => Ok(()),
            Ok(Access::Ready) => {
                self.ts.release_initializer(t, false);
                Ok(())
            }
            Err(_) => match thrown {
                // Interrupts and VM stack stops do not poison a CLI type.
                Some(e) if !crate::exceptions::catchable(&e) => {
                    self.ts.release_initializer(t, true);
                    Err(e)
                }
                Some(e) => Err(self.type_init_failure(t, e)),
                None => match self.eh.failed_init.get(&t) {
                    Some(e) => Err(e.clone()),
                    None => {
                        let name = self.ts.ty(t).name.to_string();
                        Err(self.exc(RtExc::TypeInitialization(name)))
                    }
                },
            },
        }
    }

    // ---- entry point --------------------------------------------------------------------------

    /// Compile IL bodies in the application assembly without invoking Main, module
    /// initializers or class constructors. Open generics need a runtime instantiation.
    #[cfg(feature = "llvm")]
    pub fn compile_llvm(&mut self, path: &Path, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
        let id = self.load_llvm_input(path)?;
        self.compile_llvm_input(id, compiler)
    }

    #[cfg(feature = "llvm")]
    fn load_llvm_input(&mut self, path: &Path) -> Result<AsmId, String> {
        self.ts.universe.configure_for(path);
        self.ts.universe.load_file(path)
    }

    #[cfg(feature = "llvm")]
    fn compile_llvm_input(&mut self, id: AsmId, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
        let assembly = self.ts.universe.get(id).clone();
        for rid in 1..=assembly.method_count() {
            if assembly.method_def(rid)?.rva == 0 && !crate::translate::accessor_candidate(&mut self.ts, id, rid) {
                continue;
            }
            let method = self.ts.method_from_def(id, rid);
            if let Ok(method) = &method {
                let md = self.ts.method(*method);
                if compiler.standalone()
                    && !compiler.wants_function(&format!("{}::{}", self.ts.ty(md.owner).name, md.name))
                {
                    continue;
                }
            }
            let body = method.and_then(|method| {
                let md = self.ts.method(method);
                if md.sig().generic_arity != 0 || self.ts.ty(md.owner).generic_params != 0 {
                    return Err("open generic method".into());
                }
                if compiler.standalone() && md.sig().has_this {
                    return Err("instance method requires a receiver".into());
                }
                let guards = crate::jit::llvm_guards(md.sig());
                if compiler.standalone() {
                    crate::llvm::eligible_export(self, method, compiler)?;
                }
                let p = crate::translate::translate(self, method)?;
                if !p.vararg && !crate::async_rt::is_async(self, method) {
                    p.set_param_guards(guards);
                }
                Ok(p)
            });
            match body {
                Ok(p) if compiler.wants_record(&p.name) => {
                    use crate::extops::{LDFLD, STFLD};
                    use crate::metadata::SigType;
                    use crate::types::Store;
                    use lumen_vm::bytecode::jit::llvm::RecordOp;
                    let method = self.ts.method(p.data.method);
                    let params = method.sig().params.get(..compiler.record_parameter_count())
                        .ok_or("missing record parameter")?;
                    let Some(parameter @ SigType::Class(_)) = params.first() else {
                        return Err("a standalone record requires a class parameter".into());
                    };
                    if !params.iter().all(|p| p == parameter) {
                        return Err("expected record parameters of the same class".into());
                    }
                    let parameter = parameter.clone();
                    let owner = self.ts.type_of_sig(method.asm, &parameter)?;
                    self.ts.ensure_layout(owner)?;
                    // Resolve the original token's layout back to a name. The
                    // C array has no managed object header or CLR offsets.
                    let mut keys = HashMap::new();
                    for &fid in &self.ts.ty(owner).fields {
                        let fd = self.ts.field(fid);
                        if !fd.is_static() && keys.insert(fd.offset as usize, fd).is_some() {
                            return Err("ambiguous overlapping record fields".into());
                        }
                    }
                    compiler.add_with_fields(self, &p, 0..usize::from(p.nparams), 0, |i, fields| {
                        if !matches!(i.opcode(), LDFLD | STFLD) {
                            return None;
                        }
                        let (offset, store, indirect) = crate::objects::field_parts(i.aux);
                        let fd = keys.get(&offset.checked_sub(8)?)?;
                        if indirect || store != Store::R8 || fd.store != Store::R8 {
                            return None;
                        }
                        let field = fields.index(&fd.name)?;
                        match i.opcode() {
                            LDFLD => Some(RecordOp::Load { dst: i.a(), base: i.b(), field }),
                            STFLD if !fd.is_init_only() => Some(RecordOp::Store { base: i.a(), src: i.b(), field }),
                            _ => None,
                        }
                    })?;
                }
                Ok(p) if compiler.standalone() => crate::llvm::export(self, compiler, p)?,
                Ok(p) => compiler.add_hosted(self, &p)?,
                Err(e) => compiler.skipped.push((assembly.method_name(rid).to_owned(), e)),
            }
        }
        Ok(())
    }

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
        let app = crate::corelib::bootstrap::wanted().then_some(path);
        match self.run_main(id, app) {
            Ok(code) => code,
            Err(_) if self.interrupted() => {
                self.flush();
                134
            }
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

    /// Execute a preloaded assembly without installing host properties.
    pub fn run_entry(&mut self, asm: AsmId) -> Result<i32, String> {
        self.run_main(asm, None)
    }

    fn run_main(&mut self, asm: AsmId, app: Option<&Path>) -> Result<i32, String> {
        crate::corelib::bootstrap::prepare_main(self, app)
            .map_err(|msg| format!("Unhandled exception during runtime startup. {msg}"))?;
        let a = self.ts.universe.get(asm).clone();
        let token = a.entry_point().ok_or("lumen-cil: the assembly has no entry point")?;
        if token.table() != Some(cildec::TableId::MethodDef) {
            return Err("lumen-cil: unsupported entry point".into());
        }
        let m = self.ts.method_from_def(asm, token.rid())?;
        self.assemblies.entry = Some(asm);
        let f = self.method_value(m);
        let takes_args = !self.ts.method(m).sig().params.is_empty();
        let returns = self.ts.method(m).sig().returns_value();
        let args: Vec<Value> = if takes_args {
            let strings = self.args.clone();
            match self.new_string_array(&strings) {
                Ok(a) => vec![a],
                Err(e) => return Err(self.unhandled_text(&e)),
            }
        } else {
            Vec::new()
        };
        let th = self.th;
        // SAFETY: the main thread outlives the call and nothing else holds a reference to it.
        let r = lumen_vm::bytecode::call1(self, unsafe { &mut *th }, f, &args);
        let r = r.and_then(|v| {
            self.poll_interrupt()?;
            self.finish_foreground_threads()?;
            crate::corelib::natives::assembly::on_process_exit(self)?;
            Ok(v)
        });
        self.flush();
        let r = match self.eh.worker_failure.take() {
            Some(e) => Err(e),
            None => r,
        };
        match r {
            Ok(v) => Ok(if returns { v.as_i4().unwrap_or(0) } else { crate::corelib::exit_code() }),
            Err(_) if self.interrupted() => Err(RtExc::Interrupted.message()),
            Err(e) => {
                let text = self.unhandled_text(&e);
                self.flush();
                Err(text)
            }
        }
    }
}

/// The length of a trailing, unfinished UTF-8 sequence of `b`.
fn incomplete_utf8_tail(b: &[u8]) -> usize {
    for back in 1..=3.min(b.len()) {
        let c = b[b.len() - back];
        if c & 0xC0 == 0x80 {
            continue;
        }
        let need = match c {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if need > back { back } else { 0 };
    }
    0
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.release_frame_stacks();
        // SAFETY: the main thread was boxed by `new` and is not running.
        unsafe { drop(Box::from_raw(self.main_th)) };
    }
}

/// A single assembly and its resolution scope for a multi-export compilation.
/// Separate inputs can have the same assembly name. Keep each with its own
/// universe so name-based binding cannot substitute one assembly for another.
#[cfg(feature = "llvm")]
pub struct LlvmAssembly {
    runtime: Runtime,
    id: AsmId,
}

#[cfg(feature = "llvm")]
impl LlvmAssembly {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut runtime = Runtime::new(Universe::new());
        let id = runtime.load_llvm_input(path)?;
        Ok(Self { runtime, id })
    }

    pub fn compile(&mut self, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
        self.runtime.compile_llvm_input(self.id, compiler)
    }
}

#[cfg(feature = "aot-dynamic")]
impl Runtime {
    /// Compile the whole program of an assembly for the dynamic tier. Public static
    /// methods named in `exports` are published next to the entry point.
    pub fn compile_dynamic(
        &mut self, path: &Path, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler, exports: &[String],
    ) -> Result<(), String> {
        let id = self.load_llvm_input(path)?;
        crate::llvm::dynamic::compile(self, id, compiler, exports)
    }
}

#[cfg(feature = "aot-dynamic")]
impl LlvmAssembly {
    pub fn compile_dynamic(
        &mut self, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler, exports: &[String],
    ) -> Result<(), String> {
        crate::llvm::dynamic::compile(&mut self.runtime, self.id, compiler, exports)
    }
}
