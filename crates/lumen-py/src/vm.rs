//! The interpreter state and its frames; the dispatch loop is the shared one (`crate::shared`).

use crate::ast::BinOp;
use crate::bytecode::*;
use crate::dict::PyDict;
use crate::object::*;
use crate::platform::{Access, Platform, PlatformRef, StdPlatform};
use lumen_common::limits::{HeapBudget, InterruptHandle};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// What a generator keeps of its frame, and the snapshot of a running frame that frame objects,
/// `locals()` and `super()` read: code, globals, locals and cells at a position.
pub struct Frame {
    pub code: Rc<Code>,
    /// One past the Python op the frame is at.
    pub pc: usize,
    pub locals: Vec<Option<Value>>,
    pub cells: Vec<Obj>,
    pub globals: Obj,
    pub names: Option<Obj>,
    pub func: Option<Obj>,
    /// `f_trace`: the local trace function.
    pub trace: Option<Value>,
    pub trace_lines: bool,
    pub trace_opcodes: bool,
    /// A generator body: its parked thread (the fields above then only describe the code,
    /// globals and function).
    pub sh: Option<Box<crate::shared::PyThread>>,
    /// The exception that a parked generator body handles.
    pub handled: Option<Obj>,
}

macro_rules! types {
    ($($f:ident : $name:expr, $layout:expr;)*) => {
        pub struct Types { $(pub $f: Obj,)* }
        impl Types {
            pub fn create() -> Types {
                Types { $($f: new_type_raw($name, $layout),)* }
            }

            /// Each type with the name of its field.
            pub(crate) fn all(&self) -> Vec<(&'static str, Obj)> {
                vec![$((stringify!($f), self.$f.clone()),)*]
            }
        }
    };
}

/// A builtin (static) type: like CPython's, never tracked by the cycle collector.
pub fn new_type_raw(name: &str, layout: Layout) -> Obj {
    Object::alloc_untracked(Object {
        cls: None.into(),
        id: std::cell::Cell::new(0),
        gc: GcCell::new(),
        dict: RefCell::new(Some(Object::new(Kind::Dict(RefCell::new(PyDict::new()))))),
        kind: Kind::Type(TypeData {
            name: RefCell::new(name.into()),
            qualname: RefCell::new(None),
            bases: RefCell::new(Vec::new()),
            mro: RefCell::new(Vec::new()),
            layout: std::cell::Cell::new(layout),
            flags: std::cell::Cell::new(TF_IMMUTABLE),
            hooks: std::cell::Cell::new((u64::MAX, 0)),
            slots: RefCell::new(None),
            version: std::cell::Cell::new(0),
            watched: std::cell::Cell::new(0),
            del_cache: std::cell::Cell::new((u64::MAX, false)),
        }),
    })
}

types! {
    object: "object", Layout::Object;
    type_: "type", Layout::Type;
    int: "int", Layout::Int;
    bool_: "bool", Layout::Int;
    float: "float", Layout::Float;
    complex: "complex", Layout::Complex;
    str_: "str", Layout::Str;
    list: "list", Layout::List;
    tuple: "tuple", Layout::Tuple;
    dict: "dict", Layout::Dict;
    set: "set", Layout::Set;
    frozenset: "frozenset", Layout::FrozenSet;
    bytes: "bytes", Layout::Bytes;
    bytearray: "bytearray", Layout::ByteArray;
    none_type: "NoneType", Layout::Other;
    notimpl_type: "NotImplementedType", Layout::Other;
    ellipsis_type: "ellipsis", Layout::Other;
    function: "function", Layout::Function;
    method: "method", Layout::Other;
    builtin_function: "builtin_function_or_method", Layout::Other;
    method_descriptor: "method_descriptor", Layout::Other;
    wrapper_descriptor: "wrapper_descriptor", Layout::Other;
    classmethod_descriptor: "classmethod_descriptor", Layout::Other;
    method_wrapper: "method-wrapper", Layout::Other;
    module: "module", Layout::Module;
    cell: "cell", Layout::Other;
    code: "code", Layout::Other;
    generator: "generator", Layout::Other;
    coroutine: "coroutine", Layout::Other;
    async_generator: "async_generator", Layout::Other;
    asend: "async_generator_asend", Layout::Other;
    traceback: "traceback", Layout::Other;
    slice: "slice", Layout::Other;
    range: "range", Layout::Other;
    property: "property", Layout::Other;
    staticmethod: "staticmethod", Layout::Other;
    classmethod: "classmethod", Layout::Other;
    super_: "super", Layout::Other;
    dict_keys: "dict_keys", Layout::Other;
    dict_values: "dict_values", Layout::Other;
    dict_items: "dict_items", Layout::Other;
    list_iterator: "list_iterator", Layout::Other;
    list_reverseiterator: "list_reverseiterator", Layout::Other;
    tuple_iterator: "tuple_iterator", Layout::Other;
    str_iterator: "str_iterator", Layout::Other;
    bytes_iterator: "bytes_iterator", Layout::Other;
    range_iterator: "range_iterator", Layout::Other;
    dict_keyiterator: "dict_keyiterator", Layout::Other;
    dict_valueiterator: "dict_valueiterator", Layout::Other;
    dict_itemiterator: "dict_itemiterator", Layout::Other;
    set_iterator: "set_iterator", Layout::Other;
    iterator: "iterator", Layout::Other;
    callable_iterator: "callable_iterator", Layout::Other;
    reversed: "reversed", Layout::Other;
    enumerate: "enumerate", Layout::Other;
    zip: "zip", Layout::Other;
    map: "map", Layout::Other;
    filter: "filter", Layout::Other;
    frame: "frame", Layout::Other;
}

/// Destination for the interpreter's stdout and stderr; embedders replace the default
/// (the process's own streams) to capture or redirect output.
pub trait Output {
    fn write_stdout(&mut self, bytes: &[u8]);
    fn write_stderr(&mut self, bytes: &[u8]);
    fn flush(&mut self) {}
}

pub struct ProcessOutput;

impl Output for ProcessOutput {
    fn write_stdout(&mut self, bytes: &[u8]) {
        use std::io::Write;
        let _ = std::io::stdout().lock().write_all(bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        use std::io::Write;
        let _ = std::io::stderr().write_all(bytes);
    }

    fn flush(&mut self) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
}

/// Failure injection of `_testcapi.set_nomemory(start, stop)`: allocation requests after the
/// first `start` fail, until `stop` requests (never, when `stop <= 0`).
pub struct NoMemory {
    pub start: i64,
    pub stop: i64,
    pub count: i64,
}

impl NoMemory {
    pub fn request(&mut self) -> bool {
        self.count += 1;
        self.count > self.start && (self.stop <= 0 || self.count <= self.stop)
    }
}

pub struct Interp {
    pub types: Types,
    pub exc_types: BTreeMap<&'static str, Obj>,
    pub builtins: Obj,
    pub modules: Obj,
    pub sys_module: Option<Obj>,
    /// The exception that the running generator handles, or outside of one the running thread.
    pub handled: Option<Obj>,
    /// The innermost one that is handled around the running generator.
    pub(crate) handled_outside: Option<Obj>,
    pub recursion_limit: usize,
    /// `_testcapi.set_nomemory`: instance allocations fail inside the window.
    pub nomemory: Option<NoMemory>,
    /// `_testinternalcapi.set_eval_frame_record`: the list that receives the name of every
    /// Python function entered.
    pub eval_record: Option<Obj>,
    pub no_tb: bool,
    pub repr_stack: Vec<usize>,
    pub out: Vec<u8>,
    pub sink: Option<Box<dyn Output>>,
    pub platform: PlatformRef,
    /// What the embedder's platform allows; interpreters this one starts get the same.
    pub(crate) access: Access,
    pub path_set: bool,
    pub script_dir: String,
    pub argv: Vec<String>,
    pub sources: BTreeMap<String, Vec<String>>,
    pub type_epoch: u64,
    /// Classes replaced by `__class__` assignment, kept alive (see `ClsCell::replace`).
    pub replaced_classes: Vec<Obj>,
    /// The marker `LOAD_METHOD` pushes in place of a method when it found a plain attribute.
    pub no_self: Obj,
    pub main_globals: Option<Obj>,
    /// The `str` objects of names.
    pub(crate) names: SharedNames,
    pub exit_code: Option<i32>,
    pub start_ns: u64,
    pub next_id: usize,
    /// What `id` adds to the numbers of objects, so that those which were loaded are shown as before.
    pub(crate) id_shift: i64,
    pub obj_new: Option<Obj>,
    pub obj_init: Option<Obj>,
    pub subclass_registry: Vec<WeakObj>,
    pub ret_val: Value,
    pub atexit: Vec<(Value, Vec<Value>, Vec<(Obj, Value)>)>,
    pub simple_namespace: Option<Obj>,
    pub interrupt: InterruptHandle,
    /// [`Interp::set_tick_budget`].
    pub(crate) ticks: Option<lumen_common::limits::TickBudget>,
    pub interrupted: bool,
    /// Runs Python signal handlers at `poll` (the interpreter of the thread that owns signals).
    pub handles_signals: bool,
    /// A Python signal handler was installed: blocking reads wait in slices to run it.
    pub catching_signals: bool,
    pub heap: HeapBudget,
    /// Object slab bytes when the budget was set: objects live in slab chunks mapped outside the
    /// counting allocator, so their growth is added to what `heap` measures.
    pub slab_base: usize,
    pub int_max_str_digits: usize,
    pub codecs: crate::codecs::CodecState,
    /// Type objects of the native classes bound with `#[class]` (see `bind::type_object`).
    pub native_types: std::collections::HashMap<std::any::TypeId, Obj>,
    /// Per-interpreter state of native modules (CPython's module state), keyed by its type.
    pub native_state: std::collections::HashMap<std::any::TypeId, Box<dyn std::any::Any>>,
    /// The current `contextvars.Context`, created on first use.
    pub context: Option<Value>,
    /// `sys.settrace` / `sys.setprofile` / `sys.monitoring` state.
    pub mon: crate::trace::Monitor,

    /// The GIL and the bookkeeping of the interpreter's Python threads (see `threads`).
    pub threads: crate::threads::Threads,
    /// The shared-loop state (segments of the frame stack, idle threads).
    pub sh: crate::shared::State,
}

pub enum GenResult {
    Yield(Value),
    Return(Value),
}

impl Interp {
    /// The native-module state `T`, created on first use.
    pub fn native_state<T: Default + 'static>(&mut self) -> &mut T {
        let slot = self
            .native_state
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()));
        slot.downcast_mut::<T>()
            .expect("native state keyed by its own type")
    }

    #[allow(clippy::new_without_default)]
    pub fn new() -> Interp {
        Interp::with_platform(Box::new(StdPlatform::new()))
    }

    pub fn with_platform(platform: Box<dyn Platform>) -> Interp {
        let access = platform.access_policy();
        let platform: Box<dyn Platform> = Box::new(crate::platform::MemPlatform::new(
            platform,
            crate::frozen::fs(),
        ));
        let start_ns = platform.monotonic_ns();
        let types = Types::create();
        let builtins = Object::new(Kind::Dict(RefCell::new(PyDict::new())));
        let modules = Object::new(Kind::Dict(RefCell::new(PyDict::new())));
        let mut it = Interp {
            types,
            exc_types: BTreeMap::new(),
            builtins,
            modules,
            sys_module: None,
            handled: None,
            handled_outside: None,
            recursion_limit: 1000,
            nomemory: None,
            eval_record: None,
            no_tb: false,
            repr_stack: Vec::new(),
            out: Vec::new(),
            sink: None,
            platform: Rc::new(RefCell::new(platform)),
            access,
            path_set: false,
            script_dir: ".".into(),
            argv: Vec::new(),
            sources: BTreeMap::new(),
            type_epoch: 0,
            replaced_classes: Vec::new(),
            no_self: Object::new(Kind::Instance),
            main_globals: None,
            names: Default::default(),
            exit_code: None,
            start_ns,
            next_id: 1,
            id_shift: 0,
            obj_new: None,
            obj_init: None,
            subclass_registry: Vec::new(),
            ret_val: Value::None,
            atexit: Vec::new(),
            simple_namespace: None,
            interrupt: InterruptHandle::new(),
            ticks: None,
            interrupted: false,
            handles_signals: false,
            catching_signals: false,
            heap: HeapBudget::NONE,
            slab_base: 0,
            int_max_str_digits: crate::limits::DEFAULT_INT_MAX_STR_DIGITS,
            codecs: Default::default(),
            native_types: std::collections::HashMap::new(),
            native_state: std::collections::HashMap::new(),
            context: None,
            mon: crate::trace::Monitor::new(),
            threads: Default::default(),
            sh: Default::default(),
        };
        it.bootstrap_types();
        crate::builtins::init(&mut it);
        let builtins = it.builtins.clone();
        crate::saved::anchors::born(&mut it, "builtins", None, &builtins);
        it
    }

    pub fn set_output(&mut self, sink: Box<dyn Output>) {
        self.flush_out();
        self.sink = Some(sink);
    }

    pub fn flush_out(&mut self) {
        if !self.out.is_empty() {
            match &mut self.sink {
                Some(s) => {
                    s.write_stdout(&self.out);
                    s.flush();
                }
                None => {
                    let mut p = self.platform.borrow_mut();
                    p.write_stdout(&self.out);
                    p.flush_stdout();
                }
            }
            self.out.clear();
        }
    }

    pub fn write_stdout(&mut self, s: &str) {
        self.out
            .extend_from_slice(lumen_common::smuggle::unescape_text(s).as_bytes());
        if self.out.len() > 1 << 16 {
            self.flush_out();
        }
    }

    /// `write(2)` through the platform; descriptors 1 and 2 go to the output sink when one is
    /// set, after the buffered print output.
    pub fn fd_write(&mut self, fd: i32, data: &[u8]) -> R<crate::platform::PResult<usize>> {
        if fd == 1 || fd == 2 {
            self.flush_out();
            if let Some(s) = &mut self.sink {
                if fd == 1 {
                    s.write_stdout(data);
                    s.flush();
                } else {
                    s.write_stderr(data);
                }
                return Ok(Ok(data.len()));
            }
        }
        if fd > 2 {
            self.wait_fd(fd, lumen_os::poll::POLLOUT)?;
            // a write to a full pipe or socket can block for as long as its reader takes
            let fs = self.platform.borrow().filesystem();
            return Ok(self.unlocked(move || fs.write(fd, data, None)).map_err(Into::into));
        }
        Ok(self.platform.borrow_mut().fd_write(fd, data, None))
    }

    pub fn write_stderr(&mut self, s: &str) {
        self.flush_out();
        let s = lumen_common::smuggle::unescape_text(s);
        match &mut self.sink {
            Some(k) => k.write_stderr(s.as_bytes()),
            None => self.platform.borrow_mut().write_stderr(s.as_bytes()),
        }
    }

    // ---- frames ----------------------------------------------------------------------------

    pub fn new_frame(
        &self,
        code: Rc<Code>,
        globals: Obj,
        names: Option<Obj>,
        func: Option<Obj>,
        closure: &[Obj],
    ) -> Frame {
        let mut cells: Vec<Obj> = Vec::with_capacity(code.cellvars.len() + closure.len());
        for _ in 0..code.cellvars.len() {
            cells.push(Object::new(Kind::Cell(RefCell::new(None))));
        }
        cells.extend(closure.iter().cloned());
        let locals = vec![None; code.varnames.len()];
        Frame {
            locals,
            pc: 0,
            code,
            cells,
            globals,
            names,
            func,
            trace: None,
            trace_lines: true,
            trace_opcodes: false,
            sh: None,
            handled: None,
        }
    }

    /// Runs `code` as a module-style frame: names resolve through `locals` then `globals`.
    pub fn run_code(&mut self, code: Rc<Code>, globals: Obj, locals: Obj) -> R<Value> {
        self.run_code_closure(code, globals, locals, &[])
    }

    /// `run_code` for a code object with free variables bound to `closure`'s cells.
    pub fn run_code_closure(&mut self, code: Rc<Code>, globals: Obj, locals: Obj, closure: &[Obj]) -> R<Value> {
        self.run_ns(&code, &globals, &locals, closure)
    }

    /// While an interrupt is pending, whatever a script was in the middle of (possibly a
    /// consequence of an aborted big-integer operation) is replaced by `KeyboardInterrupt`, so
    /// handlers for ordinary exceptions never see it.
    pub(crate) fn supersede_by_interrupt(&mut self, e: Obj) -> Obj {
        if self.interrupt.is_interrupted() && !self.exc_is(&e, "KeyboardInterrupt") {
            return self.interrupt_exc();
        }
        e
    }

    /// The exception that is handled, which `sys.exception()` gives.
    pub(crate) fn exception(&self) -> Option<&Obj> {
        self.handled.as_ref().or(self.handled_outside.as_ref())
    }

    pub(crate) fn link_context(&mut self, exc: &Obj) {
        let Kind::Exception(d) = &exc.kind else { return };
        {
            let mut d = d.borrow_mut();
            if d.ctx_set {
                return;
            }
            d.ctx_set = true;
        }
        let Some(h) = self.exception().cloned() else { return };
        if Obj::ptr_eq(&h, exc) {
            return;
        }
        let context_of = |e: &Obj| match &e.kind {
            Kind::Exception(cd) => cd.borrow().context.clone(),
            _ => None,
        };
        // cut a chain that leads back to `exc`, and stop at a cycle (Floyd's algorithm)
        let mut o = h.clone();
        let mut slow = h.clone();
        let mut toggle = false;
        while let Some(context) = context_of(&o) {
            if Obj::ptr_eq(&context, exc) {
                if let Kind::Exception(od) = &o.kind {
                    od.borrow_mut().context = None;
                }
                break;
            }
            o = context;
            if Obj::ptr_eq(&o, &slow) {
                break;
            }
            if toggle {
                match context_of(&slow) {
                    Some(next) => slow = next,
                    None => break,
                }
            }
            toggle = !toggle;
        }
        d.borrow_mut().context = Some(h);
    }

    /// `a + b` for an exact `str` `a` and a `str` `b`, growing `a` in place when this is its only
    /// reference (the shared loop's `local += x`, which released the local's reference first).
    pub(crate) fn str_append_owned(&mut self, a: Value, b: &Value) -> R<Value> {
        let (Value::Obj(mut ao), Some(by)) = (a, b.as_pystr()) else {
            unreachable!("str_append_owned on non-strings")
        };
        let Kind::Str(ax) = &ao.kind else { unreachable!() };
        self.check_str_len(ax.s.len() + by.s.len())?;
        if let Some(o) = Obj::get_mut(&mut ao) {
            if let Kind::Str(p) = &mut o.kind {
                if p.append_in_place(by) {
                    return Ok(Value::Obj(ao));
                }
            }
        }
        let Kind::Str(ax) = &ao.kind else { unreachable!() };
        Ok(Value::Obj(Object::new(Kind::Str(PyStr::grown(ax, by)))))
    }

    /// A global name read: `globals[name]` (through `__getitem__`, so a dict subclass's
    /// `__missing__` applies), then the builtins.
    pub fn load_global(&mut self, globals: &Obj, name: &Obj) -> R<Option<Value>> {
        if globals.cls.is_some() {
            match self.getitem(&Value::Obj(globals.clone()), &Value::Obj(name.clone())) {
                Ok(v) => return Ok(Some(v)),
                Err(e) if self.exc_is(&e, "KeyError") => {}
                Err(e) => return Err(e),
            }
        } else if let Some(v) = dict_get_name(globals, name) {
            return Ok(Some(v));
        }
        Ok(dict_get_name(&self.builtins, name))
    }

    pub fn exc_matches(&mut self, exc: &Value, ty: &Value) -> R<bool> {
        if let Some(items) = ty.tuple_items() {
            for t in items {
                if self.exc_matches(exc, t)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        match ty {
            Value::Obj(c) if matches!(c.kind, Kind::Type(_)) => {
                if !self.is_subtype(c, &self.exc_type("BaseException")) {
                    return Err(self.new_exc_str(
                        "TypeError",
                        "catching classes that do not inherit from BaseException is not allowed",
                    ));
                }
                match exc {
                    Value::Obj(e) => {
                        let et = self.type_of_obj(e);
                        Ok(self.is_subtype(&et, c))
                    }
                    _ => Ok(false),
                }
            }
            _ => Err(self.new_exc_str(
                "TypeError",
                "catching classes that do not inherit from BaseException is not allowed",
            )),
        }
    }

    pub fn exc_is(&self, e: &Obj, name: &str) -> bool {
        let et = self.type_of_obj(e);
        let t = self.exc_type(name);
        self.is_subtype(&et, &t)
    }

    pub fn do_raise(&mut self, exc: Option<Value>, cause: Option<Value>) -> R<Obj> {
        let exc = match exc {
            None => match self.exception().cloned() {
                Some(h) => {
                    self.no_tb = true;
                    return Ok(h);
                }
                None => {
                    return Err(self.new_exc_str("RuntimeError", "No active exception to reraise"))
                }
            },
            Some(e) => e,
        };
        let e = self.exc_from_value(exc)?;
        if let Some(c) = cause {
            let cv = match c {
                Value::None => None,
                v => Some(self.exc_from_value(v)?),
            };
            if let Kind::Exception(d) = &e.kind {
                let mut d = d.borrow_mut();
                d.cause = cv;
                d.suppress_context = true;
            }
        }
        Ok(e)
    }

    fn exc_from_value(&mut self, v: Value) -> R<Obj> {
        match &v {
            Value::Obj(o) if matches!(o.kind, Kind::Exception(_)) => Ok(o.clone()),
            Value::Obj(o)
                if matches!(o.kind, Kind::Type(_))
                    && self.is_subtype(o, &self.exc_type("BaseException")) =>
            {
                let r = self.call(&v, Vec::new(), Vec::new())?;
                match r {
                    Value::Obj(e) if matches!(e.kind, Kind::Exception(_)) => Ok(e),
                    _ => Err(self.new_exc_str(
                        "TypeError",
                        "calling exception class did not return an exception instance",
                    )),
                }
            }
            _ => Err(self.new_exc_str("TypeError", "exceptions must derive from BaseException")),
        }
    }

    pub fn int_binop_fast(op: BinOp, a: i64, b: i64) -> Option<Value> {
        match op {
            BinOp::Add => a.checked_add(b).map(Value::Int),
            BinOp::Sub => a.checked_sub(b).map(Value::Int),
            BinOp::Mult => a.checked_mul(b).map(Value::Int),
            _ => None,
        }
    }

}

pub(crate) fn cell_name(code: &Code, i: usize) -> String {
    if i < code.cellvars.len() {
        code.cellvars[i].to_string()
    } else {
        code.freevars
            .get(i - code.cellvars.len())
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
}

pub fn dict_get_name(d: &Obj, name: &Obj) -> Option<Value> {
    if let (Kind::Dict(dd), Kind::Str(s)) = (&d.kind, &name.kind) {
        let dd = dd.borrow();
        return dd
            .find_str(s.hash(), &s.s)
            .and_then(|i| dd.value(i));
    }
    None
}

pub fn dict_set_name(d: &Obj, name: &Obj, v: Value) {
    if let (Kind::Dict(dd), Kind::Str(s)) = (&d.kind, &name.kind) {
        let mut dd = dd.borrow_mut();
        match dd.find_str(s.hash(), &s.s) {
            Some(i) => dd.set_val(i, v),
            None => {
                dd.insert_new(s.hash(), Value::Obj(name.clone()), v);
            }
        }
    }
}

pub fn dict_del_name(d: &Obj, name: &Obj) -> Option<Value> {
    if let (Kind::Dict(dd), Kind::Str(s)) = (&d.kind, &name.kind) {
        let mut dd = dd.borrow_mut();
        let i = dd.find_str(s.hash(), &s.s)?;
        return dd.remove(i).map(|e| e.val);
    }
    None
}

pub fn dict_get_str(d: &Obj, name: &str) -> Option<Value> {
    if let Kind::Dict(dd) = &d.kind {
        let dd = dd.borrow();
        return dd
            .find_str(hash_str(name), name)
            .and_then(|i| dd.value(i));
    }
    None
}

pub fn dict_set_str(d: &Obj, name: &str, v: Value) {
    if let Kind::Dict(dd) = &d.kind {
        let mut dd = dd.borrow_mut();
        let h = hash_str(name);
        match dd.find_str(h, name) {
            Some(i) => dd.set_val(i, v),
            None => {
                dd.insert_new(h, Value::str(name), v);
            }
        }
    }
}

pub fn dict_del_str(d: &Obj, name: &str) -> Option<Value> {
    if let Kind::Dict(dd) = &d.kind {
        let mut dd = dd.borrow_mut();
        let i = dd.find_str(hash_str(name), name)?;
        return dd.remove(i).map(|e| e.val);
    }
    None
}

impl Object {
    pub fn as_str_kind(&self) -> Option<&str> {
        match &self.kind {
            Kind::Str(s) => Some(&s.s),
            _ => None,
        }
    }
}
