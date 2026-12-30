//! The runtime state natives and the dispatch loop's slow paths run against: globals, classes,
//! loaded scripts, output, error reporting, the host hooks (script loading, node paths), and
//! the call protocol for natives. The runtime is also the dispatch loop's language (`lang`).

use std::any::TypeId;
use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::heap::Gc;

use crate::class::{class_ref, ClassObj, Instance};
use crate::obj::{alloc, payload, CallableObj, NativeEntry, NativeFn, Obj, ObjKind};
use crate::value::Value;

pub type VmThread = lumen_vm::bytecode::Thread<Runtime>;

/// The name natives use for the runtime (`lumen_bind` recognizes `&mut ...Ctx` parameters).
pub type GdCtx = Runtime;

/// Reads a script's source by its path (`res://...` or relative); `None` when it does not exist.
pub type Loader = Box<dyn FnMut(&str) -> Option<String>>;

/// Resolves `$Path` / `%Unique` from an object (no scene tree: the host decides).
pub type NodeHook = Box<dyn FnMut(&mut Runtime, &Value, &str, bool) -> Result<Value, String>>;

/// The most nested calls before "Stack overflow".
pub const MAX_DEPTH: u32 = 1024;

pub struct Runtime {
    /// What scripts may reach outside the language. A new runtime allows nothing.
    pub access: lumen_os::access::Access,
    pub globals: Vec<Value>,
    pub global_map: HashMap<Rc<str>, u32>,
    /// Native and host classes by name (`Object`, `RefCounted`, `Vector2`, ...).
    pub classes: HashMap<Rc<str>, Gc<Obj>>,
    /// Host value classes by Rust type.
    pub host_classes: HashMap<TypeId, Gc<Obj>>,
    /// Native modules (`lumen_bind` `#[module]`) scripts name as globals of their names, with what
    /// they declare.
    pub modules: Vec<Rc<lumen_bind::signature::Module>>,
    /// Global script classes (`class_name`): name to script path.
    pub global_scripts: HashMap<Rc<str>, Rc<str>>,
    /// Loaded scripts by path.
    pub scripts: HashMap<Rc<str>, Value>,
    /// Scripts being compiled (cyclic references).
    pub(crate) loading: Vec<Rc<str>>,
    pub loader: Option<Loader>,
    pub node_hook: Option<NodeHook>,
    /// Where `print` writes (a line without its newline).
    pub output: Box<dyn FnMut(&str)>,
    /// Where errors and `printerr` write.
    pub err_output: Box<dyn FnMut(&str)>,
    /// An error was reported (Godot's test runner then says `GDTEST_RUNTIME_ERROR`).
    pub had_error: bool,
    pub next_id: i64,
    /// The thread the loop runs on now.
    pub(crate) th: *mut VmThread,
    pub(crate) main_th: *mut VmThread,
    /// The native function being called.
    pub(crate) callee: Option<Gc<Obj>>,
    pub rng: u64,
    /// Strings interned for constants (field names, method names).
    pub(crate) interned: HashMap<Rc<str>, Value>,
    /// The values of the host that saved states refer to by name ([`Runtime::set_permanent`]).
    pub(crate) permanent: lumen_vm::saved::Permanent<Value>,
    /// The shared loop's debugger slot.
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    /// Method tables of the builtin types by Variant type id.
    pub(crate) builtin_methods: HashMap<i64, HashMap<Rc<str>, Value>>,
    pub(crate) string_statics: HashMap<Rc<str>, Value>,
    /// `call_deferred` calls, run when the entry point returns.
    pub deferred: Vec<(Value, Vec<Value>)>,
    /// Classes of scripts being compiled, by path.
    pub(crate) loading_classes: HashMap<Rc<str>, Gc<Obj>>,
    /// `printraw` output not yet ended by a newline.
    pub(crate) raw: String,
    /// Compiling an image: loaded scripts' static initializers wait for the image's load.
    pub defer_static_init: bool,
    interrupt: Option<lumen_common::limits::InterruptHandle>,
    pub(crate) ticks: Option<lumen_common::limits::TickBudget>,
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime::new()
    }
}

impl Runtime {
    /// A runtime with the language built-ins (utility functions, `Object`, `RefCounted`).
    pub fn new() -> Runtime {
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_DEPTH);
        let main = Box::into_raw(main);
        let mut rt = Runtime {
            access: Default::default(),
            globals: Vec::new(),
            global_map: HashMap::new(),
            classes: HashMap::new(),
            host_classes: HashMap::new(),
            modules: Vec::new(),
            global_scripts: HashMap::new(),
            scripts: HashMap::new(),
            loading: Vec::new(),
            loader: None,
            node_hook: None,
            output: Box::new(|s| println!("{s}")),
            err_output: Box::new(|s| eprintln!("{s}")),
            had_error: false,
            next_id: 1,
            th: main,
            main_th: main,
            callee: None,
            rng: 0x853c_49e6_748f_ea9b,
            interned: HashMap::new(),
            permanent: Default::default(),
            debug: Default::default(),
            builtin_methods: HashMap::new(),
            string_statics: HashMap::new(),
            deferred: Vec::new(),
            loading_classes: HashMap::new(),
            raw: String::new(),
            defer_static_init: false,
            interrupt: None,
            ticks: None,
        };
        crate::builtins::install(&mut rt);
        rt
    }

    /// The thread natives run on.
    pub fn thread(&mut self) -> &mut VmThread {
        // SAFETY: `th` points at the main thread or a coroutine thread being run.
        unsafe { &mut *self.th }
    }

    pub fn set_global(&mut self, name: &str, v: Value) {
        match self.global_map.get(name) {
            Some(&i) => self.globals[i as usize] = v,
            None => {
                self.global_map.insert(name.into(), self.globals.len() as u32);
                self.globals.push(v);
            }
        }
    }

    pub fn get_global(&self, name: &str) -> Option<Value> {
        self.global_map.get(name).map(|&i| self.globals[i as usize].clone())
    }

    /// A native function value.
    pub fn native(&self, name: &str, f: NativeEntry, upvals: Vec<Value>) -> Value {
        Value::Func(alloc(ObjKind::Native(NativeFn { f, name: name.into(), upvals, arity: None, raw: None, leaf: false })))
    }

    /// The values bound to the native being called.
    pub fn callee_upvals(&self) -> Vec<Value> {
        match &self.callee {
            // SAFETY: native function objects are never mutably borrowed.
            Some(g) => match unsafe { &payload(g).kind } {
                ObjKind::Native(n) => n.upvals.clone(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// An interned string value (constant field and method names share one buffer).
    pub fn intern(&mut self, s: &str) -> Value {
        if let Some(v) = self.interned.get(s) {
            return v.clone();
        }
        let v = Value::str(s);
        self.interned.insert(s.into(), v.clone());
        v
    }

    // ---- output and errors ----------------------------------------------------------------------

    pub fn print_line(&mut self, s: &str) {
        if self.raw.is_empty() {
            (self.output)(s);
        } else {
            let line = std::mem::take(&mut self.raw) + s;
            (self.output)(&line);
        }
    }

    /// `printraw`: output without a line end (completed lines go out at once).
    pub fn print_raw(&mut self, s: &str) {
        self.raw.push_str(s);
        while let Some(i) = self.raw.find('\n') {
            let line: String = self.raw.drain(..=i).collect();
            (self.output)(&line[..line.len() - 1]);
        }
    }

    /// Flush pending `printraw` output.
    pub fn flush_raw(&mut self) {
        if !self.raw.is_empty() {
            let line = std::mem::take(&mut self.raw);
            (self.output)(&line);
        }
    }

    pub fn print_err(&mut self, s: &str) {
        (self.err_output)(s);
    }

    /// A runtime error of a script function (`>> SCRIPT ERROR at path:line on func(): msg`).
    pub fn script_error(&mut self, path: &str, line: u32, func: &str, msg: &str) {
        self.had_error = true;
        let s = format!(">> SCRIPT ERROR at {path}:{line} on {func}(): {msg}");
        (self.err_output)(&s);
    }

    /// An engine error (`>> ERROR: msg`, with an optional explanation line).
    pub fn engine_error(&mut self, msg: &str, explanation: Option<&str>) {
        self.had_error = true;
        (self.err_output)(&format!(">> ERROR: {msg}"));
        if let Some(e) = explanation {
            (self.err_output)(&format!(">>   {e}"));
        }
    }

    pub fn engine_warning(&mut self, msg: &str) {
        self.had_error = true;
        (self.err_output)(&format!(">> WARNING: {msg}"));
    }

    // ---- classes --------------------------------------------------------------------------------

    pub fn class(&self, name: &str) -> Option<Gc<Obj>> {
        self.classes.get(name).cloned()
    }

    /// Register a native class (an engine base class or a host class).
    pub fn add_class(&mut self, c: ClassObj) -> Gc<Obj> {
        let name = c.name.clone();
        let g = alloc(ObjKind::Class(c));
        self.classes.insert(name, g.clone());
        g
    }

    pub fn new_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// A bare instance of `class` (fields at their type defaults; no initializers run).
    pub fn alloc_instance(&mut self, class: &Gc<Obj>) -> Value {
        // SAFETY: classes are not mutably borrowed once built.
        let c = unsafe { class_ref(class) };
        let fields = c.fields.iter().map(|f| crate::types::default_value(&f.ty)).collect();
        let id = self.new_id();
        Value::Object(alloc(ObjKind::Instance(Instance {
            class: class.clone(),
            fields,
            conns: Vec::new(),
            freed: false,
            id,
            meta: Vec::new(),
            native: None,
        })))
    }

    // ---- calls ----------------------------------------------------------------------------------

    /// Call a function value (bytecode or native) with `args`.
    pub fn call_fn(&mut self, f: &Value, args: &[Value]) -> Result<Value, Value> {
        crate::bind::enter(self);
        let th = self.th;
        // SAFETY: the thread outlives the call; natives hold no other reference to it.
        lumen_vm::bytecode::call1(self, unsafe { &mut *th }, f.clone(), args)
    }

    /// Call a function at compile time (constant folding); failures fold to nothing.
    pub fn call_fn_quiet(&mut self, f: &Value, args: &[Value]) -> Option<Value> {
        let had = self.had_error;
        let r = self.call_fn(f, args).ok();
        self.had_error = had;
        r
    }

    /// Call a `Callable`.
    pub fn call_callable(&mut self, c: &Value, args: &[Value]) -> Result<Value, Value> {
        let (f, full) = self.resolve_callable(c, args)?;
        self.call_fn(&f, &full)
    }

    /// The function a callable runs and its full argument list (receiver first for methods).
    pub fn resolve_callable(&mut self, c: &Value, args: &[Value]) -> Result<(Value, Vec<Value>), Value> {
        let Value::Callable(g) = c else {
            return Err(Value::str("Attempt to call a non-callable value."));
        };
        // SAFETY: callables are immutable once made.
        match unsafe { &payload(g).kind } {
            ObjKind::Callable(k) => match k {
                CallableObj::Null => Err(Value::str("Attempt to call an invalid Callable.")),
                CallableObj::Lambda { func, this, .. } => {
                    let mut full = Vec::with_capacity(args.len() + 1);
                    full.push(this.clone());
                    full.extend_from_slice(args);
                    Ok((func.clone(), full))
                }
                CallableObj::Native { func, this, .. } => {
                    let mut full = Vec::with_capacity(args.len() + 1);
                    if let Some(t) = this {
                        full.push(t.clone());
                    }
                    full.extend_from_slice(args);
                    Ok((func.clone(), full))
                }
                CallableObj::Method { obj, name } => {
                    let (obj, name) = (obj.clone(), name.clone());
                    if let Value::Object(o) = &obj {
                        // SAFETY: instances are only borrowed mutably for field writes.
                        if unsafe { crate::class::instance_ref(o) }.is_some_and(|i| i.freed) {
                            return Err(Value::string(format!(
                                "Attempt to call function 'null::{} (Callable)' on a null instance.",
                                name.as_str()
                            )));
                        }
                    }
                    let f = crate::lang::method_of(self, &obj, name.as_str())?;
                    let mut full = Vec::with_capacity(args.len() + 1);
                    full.push(obj);
                    full.extend_from_slice(args);
                    Ok((f, full))
                }
                CallableObj::Bound { inner, args: bound } => {
                    let mut all = args.to_vec();
                    all.extend(bound.iter().cloned());
                    let inner = inner.clone();
                    self.resolve_callable(&inner, &all)
                }
                CallableObj::Unbound { inner, n } => {
                    let keep = args.len().saturating_sub(*n);
                    let inner = inner.clone();
                    self.resolve_callable(&inner, &args[..keep])
                }
            },
            _ => Err(Value::str("Attempt to call a non-callable value.")),
        }
    }

    /// Call method `name` of `obj`.
    pub fn call_method(&mut self, obj: &Value, name: &str, args: &[Value]) -> Result<Value, Value> {
        let f = crate::lang::method_of(self, obj, name)?;
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push(obj.clone());
        full.extend_from_slice(args);
        self.call_fn(&f, &full)
    }
}

/// The message of the error a script stopped by [`Runtime::set_interrupt`] fails with.
pub const INTERRUPTED: &str = "interrupted";

/// Whether `exc` is the error of an interrupt. Script errors are `String`s that the function
/// raising them reports and catches (it returns null); this one is a `StringName`, which no
/// function catches (`Lang::catchable`), so it ends every call on the stack.
#[inline]
pub fn is_interrupt(exc: &Value) -> bool {
    matches!(exc, Value::StrName(_))
}

impl Runtime {
    /// Stop the running script when `handle` is interrupted (from any thread): the calls on the
    /// stack end with the error [`is_interrupt`] recognizes (its text is [`INTERRUPTED`]), and
    /// while the flag stays set every later safepoint raises it again. The flag is polled at
    /// loop backedges and function entries.
    pub fn set_interrupt(&mut self, handle: lumen_common::limits::InterruptHandle) {
        self.interrupt = Some(handle);
    }

    /// Count the loop turns and calls that scripts run, and hold them to `budget`. Set it before the
    /// first script runs: what was compiled to native code before counts only some of them.
    ///
    /// Scripts cannot be paused: with [`WhenSpent::Pause`](lumen_common::limits::WhenSpent::Pause) they
    /// fail when out of ticks, with `Wait` their thread sleeps until another one refills the budget.
    pub fn set_tick_budget(&mut self, budget: Option<lumen_common::limits::TickBudget>) {
        self.ticks = budget;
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
    pub fn poll_interrupt(&self) -> Result<(), Value> {
        if self.interrupted() {
            return Err(Value::name(INTERRUPTED));
        }
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        #[cfg(feature = "jit")]
        lumen_vm::bytecode::jit::forget_waiting();
        // SAFETY: the main thread was boxed by `new` and is not running.
        unsafe { drop(Box::from_raw(self.main_th)) };
    }
}
