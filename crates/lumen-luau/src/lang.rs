//! The Luau runtime as the language of the shared dispatch loop (`lumen_vm::bytecode`): fast
//! hooks over tables, strings and numbers with inline caches; slow hooks through `ops`; Luau
//! functions, upvalue cells and coroutines on the runtime heap; natives through
//! `Runtime::call_into`'s protocol; `pcall` / `xpcall` as built-in bytecode (so a coroutine can
//! yield across them, as in Luau); error positions and tracebacks as upstream reports them.
//!
//! Error positions: a runtime error (`luaG_runerror`, `luaL_error`) raised by an operation of a
//! Luau frame or by a native it calls gets that frame's `chunk:line: ` when the loop sees it
//! raised (`Lang::throw_at`); `error(v, level)` positions itself through [`where_hook`]; an error
//! coming back out of a Luau call a native made (`ErrKind::Passing`) is left as it is. The
//! built-in bytecode functions count as C functions: no position, `[C]` in traces.

#[cfg(feature = "aot-dynamic")]
pub use crate::ir::compile_dynamic;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lumen_vm::bytecode::{
    self as bc, ArithOp, Builder, CallOther, Callee, Captured, Closure, CmpOp, ExtCtx, ExtFlow, Exit, ForPart,
    IterStep, Lang, NativeCall, NativeRet, Op, Proto, Site, VmError,
};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{
    vec_layout, ArraySpec, VecSpec, CallSpec, CellSpec, ExtJit, FieldSpec, JitMode, JitSpec, LenSpec, PackFns, RcSpec, TableSpec, Truth, Width, Zero,
};
use lumen_vm::exec::{IcSlot, Suspend};
use lumen_vm::heap::{Gc, WeakGc};
#[cfg(feature = "jit")]
use lumen_vm::heap::GcBox;
use lumen_vm::string::ByteStr;
use lumen_vm::table::Names;

use crate::compile::{CompileTarget, FuncInfo, Sharing};
use crate::error::{ErrKind, LResult, LuauError};
use crate::extops;
use crate::memory::SMALL;
use crate::obj::{alloc, entry_of, new_closure, own_metatable, table, table_mut, CoStatus, LuauFn, Obj, ObjKind, Upval};
use crate::ops;
use crate::runtime::{Runtime, VmThread, Within, MAX_CALLS, MAX_NATIVE_DEPTH};
use crate::table::{Table, Tm};
use crate::value::Value;
#[cfg(feature = "jit")]
use crate::value::LuauPack;

/// What a prototype carries for positions and traces.
#[derive(Clone)]
pub struct ProtoInfo {
    /// `luaO_chunkid` of the chunk name (`script` in `script:line:`).
    pub src: Rc<str>,
    /// The line the function is defined on.
    pub line: u32,
    /// A built-in written in bytecode: a C function as far as positions and traces go.
    pub builtin: bool,
    /// The main function of a chunk (unnamed in traces).
    pub main: bool,
    /// The name was inferred from where the function is stored (upstream records no name).
    pub hinted: bool,
    /// `@native` (or a `--!native` module): native code is asked for at load.
    pub native: bool,
    /// The tags (bit per `Value` tag) each parameter's bytecode type admits (0: any); native
    /// code guards them at entry.
    pub param_masks: Box<[u64]>,
    pub shared: Shared,
}

/// A function made of a prototype: as long as the program has it, making the function again may give the
/// same one, as in Luau and Lua ([`Sharing`]).
#[derive(Default)]
pub struct Shared {
    kept: RefCell<WeakGc<Obj>>,
    when: Cell<Sharing>,
}

impl Clone for Shared {
    fn clone(&self) -> Shared {
        Shared::new(self.when.get())
    }
}

impl Shared {
    pub fn new(when: Sharing) -> Shared {
        Shared { kept: RefCell::default(), when: Cell::new(when) }
    }

    pub fn when(&self) -> Sharing {
        self.when.get()
    }

    /// From now on every function is a new one.
    pub(crate) fn end(&self) {
        self.when.set(Sharing::Never);
    }

    /// The function that is there, if one that `parent` makes now with `captured` would be the same.
    /// Otherwise whether to keep the new one.
    #[inline]
    fn get(&self, parent: &Closure<Runtime>, mut captured: impl Iterator<Item: Captured<Runtime>>) -> Result<Value, bool> {
        let values = self.when.get() == Sharing::Values;
        let kept = self.kept.borrow().upgrade().ok_or(true)?;
        // SAFETY: a function object never changes kind; `kept` keeps it alive.
        let ObjKind::Closure(f) = (unsafe { &payload(&kept).kind }) else { return Err(true) };
        let same_env = matches!((&f.env, env_of(parent)), (Some(a), Some(b)) if Gc::ptr_eq(a, b));
        let same = same_env && f.cl.upvals.iter().all(|then| {
            let Some(now) = captured.next() else { return false };
            let now = now.value();
            match (variable(now), variable(then)) {
                (Some(a), Some(b)) if values => match a {
                    // The variable of the function itself, which is about to get it.
                    Value::Nil => matches!(b, Value::Function(b) if Gc::ptr_eq(b, &kept)),
                    a => a.raw_eq(b),
                },
                _ => now.raw_eq(then),
            }
        });
        match same {
            true => Ok(Value::Function(kept)),
            false => Err(!values),
        }
    }

    /// The function that is there.
    pub(crate) fn kept(&self) -> Option<Gc<Obj>> {
        self.kept.borrow().upgrade()
    }

    pub(crate) fn keep(&self, made: &Value) {
        if let Value::Function(g) = made {
            *self.kept.borrow_mut() = Gc::downgrade(g);
        }
    }
}

/// What the variable `cell` holds, if that is a variable that functions share.
#[inline]
fn variable(cell: &Value) -> Option<&Value> {
    let Value::Userdata(g) = cell else { return None };
    // SAFETY: an object never changes kind; `cell` keeps it alive.
    match unsafe { &payload(g).kind } {
        ObjKind::Upval(u) => Some(&u.value),
        _ => None,
    }
}

/// The `Value` tags a parameter of bytecode type `t` may have in native code (0: any), as
/// upstream's entry checks (`buildArgumentTypeChecks`) test them.
fn param_mask(t: crate::compile::ParamType) -> u64 {
    use crate::compile::BcType;
    let m: u64 = match t.ty {
        BcType::Any => return 0,
        BcType::Nil => 1 << 0,
        BcType::Boolean => 1 << 1,
        BcType::Number => 1 << 2,
        BcType::Vector => 1 << 3,
        BcType::String => 1 << 4,
        BcType::Table => 1 << 5,
        BcType::Function => 1 << 6,
        BcType::Userdata | BcType::Tagged(_) => 1 << 7,
        BcType::Thread => 1 << 9,
        BcType::Buffer => 1 << 10,
    };
    if t.optional {
        m | 1
    } else {
        m
    }
}

/// The longest function, in instruction words, that gets native code while its chunk loads. A longer one
/// gets it in the background once it runs often, like those nobody asked it for.
const LOADED_NATIVE: usize = 1 << 14;

/// Preserve parameter guards and, if `asked` counts, `@native` requests as bytecode metadata in every
/// build.
fn apply_hints(p: &Proto<Runtime>, all: bool, asked: bool) -> bool {
    if !p.data.param_masks.is_empty() {
        p.set_param_guards(p.data.param_masks.clone());
    }
    if (all || asked && p.data.native) && p.code.len() <= LOADED_NATIVE {
        p.request_native();
        return true;
    }
    false
}

/// An inline-cache cell: the hash position (plus one) a string key was last found at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Ic(u32);

impl IcSlot for Ic {
    const EMPTY: Ic = Ic(0);

    fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

#[inline(always)]
fn hint(ic: &Cell<Ic>) -> &Cell<u32> {
    // SAFETY: `Ic` is a transparent `u32`.
    unsafe { &*(ic as *const Cell<Ic> as *const Cell<u32>) }
}

/// `g[k] = val` where no metamethod decides it: whether it was done.
fn put_field(g: &Gc<Obj>, k: &ByteStr, val: &Value, ic: &Cell<Ic>) -> bool {
    let mut t = table_mut(g);
    if t.readonly {
        return false;
    }
    match t.meta {
        // `__newindex` is for keys the table does not have.
        Some(_) => t.replace_str_hint(k, val, hint(ic)),
        None => t.set_str_hint(k, val.clone(), hint(ic)).is_ok(),
    }
}

/// What a field lookup finds.
enum Field<'a> {
    /// A value that is not nil.
    Has(&'a Value),
    /// Nothing has it.
    Absent,
    /// A function, or something else that is no table, decides.
    Other,
}

/// `g.k`, found in `g` or in the tables that its `__index` chain names.
#[inline(always)]
fn field<'a>(g: &'a Gc<Obj>, k: &ByteStr, ic: &Cell<Ic>) -> Field<'a> {
    let Some(mut t) = seen(g) else { return Field::Other };
    for _ in 0..8 {
        if let Some(v) = t.named(k, hint(ic)) {
            return Field::Has(v);
        }
        let Some(meta) = &t.meta else { return Field::Absent };
        let Some(meta) = seen(meta) else { return Field::Other };
        t = match meta.event(Tm::Index) {
            None => return Field::Absent,
            Some(Value::Table(up)) => match seen(up) {
                Some(up) => up,
                None => return Field::Other,
            },
            Some(_) => return Field::Other,
        };
    }
    Field::Other
}

/// `g.k` where no function decides it.
#[inline]
fn field_read(g: &Gc<Obj>, k: &ByteStr, ic: &Cell<Ic>) -> Option<Value> {
    match field(g, k, ic) {
        Field::Has(v) => Some(v.clone()),
        Field::Absent => Some(Value::Nil),
        Field::Other => None,
    }
}

/// The table `v` is, to read what cannot change it or run a script.
#[inline(always)]
fn seen_table(v: &Value) -> Option<&Table> {
    let Value::Table(g) = v else { return None };
    seen(g)
}

#[inline(always)]
fn seen(g: &Gc<Obj>) -> Option<&Table> {
    // SAFETY: the VM checks for a mutable borrow. Raw equality, hashing,
    // cache updates and value copies neither mutate a table nor re-enter.
    match unsafe { g.try_borrow_unguarded() }.ok().map(|o| &o.kind) {
        Some(ObjKind::Table(t)) => Some(t),
        _ => None,
    }
}

/// The table `v` is, if it may be written now without anybody being told: nothing borrows it or relies
/// on what is in it, and it is not frozen.
///
/// # Safety
/// The reference is gone before anything else gets at the table.
#[inline(always)]
#[allow(clippy::mut_from_ref)]
unsafe fn free_table(v: &Value) -> Option<&mut Table> {
    let Value::Table(g) = v else { return None };
    match &mut (*g.free_ptr()?).kind {
        ObjKind::Table(t) if !t.readonly => Some(t),
        _ => None,
    }
}

/// The payload of `g`, without a borrow guard.
///
/// # Safety
/// No mutable borrow of the object is live while the reference is used.
#[inline(always)]
pub(crate) unsafe fn payload(g: &Gc<Obj>) -> &Obj {
    &*(**g).as_ptr()
}

/// `luaO_chunkid`: how a chunk name shows in positions.
pub fn chunk_id(name: &str) -> String {
    const BUF: usize = 256;
    let b = name.as_bytes();
    let lossy = |s: &[u8]| String::from_utf8_lossy(s).into_owned();
    match b.first() {
        Some(b'=') if b.len() <= BUF => lossy(&b[1..]),
        Some(b'=') => lossy(&b[1..BUF]),
        Some(b'@') if b.len() <= BUF => lossy(&b[1..]),
        Some(b'@') => format!("...{}", lossy(&b[b.len() - (BUF - 4)..])),
        _ => {
            let max = BUF - "[string \"...\"]".len() - 1;
            let len = b.iter().take(max).position(|&c| c == b'\n' || c == b'\r').unwrap_or(b.len().min(max));
            if len < b.len() {
                format!("[string \"{}...\"]", lossy(&b[..len]))
            } else {
                format!("[string \"{name}\"]")
            }
        }
    }
}

thread_local! {
    /// The names of the runtime that a chunk is being loaded for: its string constants are among them,
    /// so field inline caches (which compare key identity) hit in every function of every chunk.
    static CHUNK_STRS: std::cell::RefCell<Option<Names<ByteStr>>> = const { std::cell::RefCell::new(None) };
}

/// Makes the string constants of every compile while alive the names of a runtime (see `CHUNK_STRS`).
struct InternScope<'a>(&'a std::cell::RefCell<Names<ByteStr>>);

impl InternScope<'_> {
    fn new(names: &std::cell::RefCell<Names<ByteStr>>) -> InternScope<'_> {
        CHUNK_STRS.with(|m| *m.borrow_mut() = Some(names.take()));
        InternScope(names)
    }
}

impl Drop for InternScope<'_> {
    fn drop(&mut self) {
        if let Some(names) = CHUNK_STRS.with(|m| m.borrow_mut().take()) {
            self.0.replace(names);
        }
    }
}

impl CompileTarget for Runtime {
    fn str_const(s: &[u8]) -> Value {
        CHUNK_STRS.with(|m| match &mut *m.borrow_mut() {
            Some(names) => Value::Str(names.get(s)),
            None => Value::str(s),
        })
    }

    fn class_const(shape: &crate::compile::ClassShape<'_>) -> Value {
        crate::class::from_shape(shape)
    }

    fn proto_data(info: &FuncInfo<'_>) -> ProtoInfo {
        ProtoInfo {
            src: chunk_id(info.chunk).into(),
            line: info.line,
            builtin: false,
            main: info.main,
            hinted: info.hinted,
            native: info.native,
            param_masks: info.param_types.iter().map(|t| param_mask(*t)).collect(),
            shared: Shared::new(info.sharing),
        }
    }
}

// ---- built-ins in bytecode -----------------------------------------------------------------------

/// The prototypes of the built-ins written in bytecode.
pub struct LibProtos {
    pub pcall: Rc<Proto<Runtime>>,
    pub xpcall: Rc<Proto<Runtime>>,
    /// `function(...) return U0(...) end`: runs a native as a coroutine body.
    pub tramp: Rc<Proto<Runtime>>,
    pub co_resume: Rc<Proto<Runtime>>,
    pub co_close: Rc<Proto<Runtime>>,
}

fn builtin_data() -> ProtoInfo {
    ProtoInfo {
        src: "[C]".into(),
        line: 0,
        builtin: true,
        main: false,
        hinted: false,
        native: false,
        param_masks: Box::new([]),
        shared: Shared::default(),
    }
}

pub(crate) fn finish(b: Builder<Runtime>) -> Rc<Proto<Runtime>> {
    Rc::new(b.finish(builtin_data()).expect("built-in bytecode verifies"))
}

impl LibProtos {
    pub fn new() -> LibProtos {
        // pcall(f, ...): R1 = f, ... . It keeps `missing` when no argument is passed, which is how
        // that differs from a nil `f`.
        let mut b = Builder::<Runtime>::new("pcall", 0, true);
        let missing = b.konst(native_entry::<pcall_missing::Op>("pcall"));
        b.load_k(0, missing);
        b.load_k(1, missing);
        b.abc(Op::Varargs, 1, 0, 0);
        let none = b.jump(Op::JumpIfEq, 1);
        let h = b.jump(Op::PushHandler, 1);
        b.abc(Op::Call, 1, 0, 0);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::LoadBool, 0, 1, 0);
        b.abc(Op::Return, 0, 0, 0);
        b.here(h).expect("short branch");
        b.abc(Op::LoadBool, 0, 0, 0);
        b.abc(Op::Return, 0, 3, 0);
        b.here(none).expect("short branch");
        b.abc(Op::Call, 1, 1, 1);
        b.abc(Op::Return, 0, 1, 0);
        b.reserve(3);
        let pcall = finish(b);

        // xpcall(f, h, ...): R0 = f, R1 = h. `throw_at` runs the handler where the error is raised
        // (the stack still intact) and replaces the error with its result.
        let mut b = Builder::<Runtime>::new("xpcall", 2, true);
        let check = b.konst(native_entry::<xpcall_check::Op>("xpcall"));
        b.load_k(2, check);
        b.abc(Op::Move, 3, 1, 0);
        b.abc(Op::Call, 2, 2, 1);
        let h = b.jump(Op::PushHandler, 2);
        b.abc(Op::Move, 2, 0, 0);
        b.abc(Op::Varargs, 3, 0, 0);
        b.abc(Op::Call, 2, 0, 0);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::LoadBool, 1, 1, 0);
        b.abc(Op::Return, 1, 0, 0);
        b.here(h).expect("short branch");
        // `throw_at` finds the handler in its register, so that is in use until here.
        let kept = b.jump(Op::JumpIf, 1);
        b.here(kept).expect("short branch");
        b.abc(Op::Move, 3, 2, 0);
        b.abc(Op::LoadBool, 2, 0, 0);
        b.abc(Op::Return, 2, 3, 0);
        b.reserve(4);
        let xpcall = finish(b);

        let mut b = Builder::<Runtime>::new("", 0, true);
        b.upvals(1);
        b.abc(Op::GetUpval, 0, 0, 0);
        b.abc(Op::Varargs, 1, 0, 0);
        b.abc(Op::Call, 0, 0, 0);
        b.abc(Op::Return, 0, 0, 0);
        b.reserve(2);
        let tramp = finish(b);
        use crate::stdlib::coroutine as co;
        let co_resume = library_proto("resume", native_entry::<co::resume_start::Op>("resume"));
        let co_close = library_proto("close", native_entry::<co::close_start::Op>("close"));
        LibProtos { pcall, xpcall, tramp, co_resume, co_close }
    }
}

fn native_func(f: &Value) -> Option<&crate::obj::NativeFunc> {
    let Value::Function(g) = f else { return None };
    // SAFETY: a native function object is never changed; `f` keeps it alive.
    match unsafe { &payload(g).kind } {
        ObjKind::Native(n) => Some(n),
        _ => None,
    }
}

impl Runtime {
    /// Run the native `callee` if it is one that calls no script; `several` takes what gave tuples from a mark on.
    #[inline(always)]
    fn run_leaf(
        &mut self,
        callee: &Value,
        args: &[Value],
        several: impl FnOnce(&mut Runtime, usize, &[Value], LResult<Value>) -> LResult<Value>,
    ) -> Option<Result<Value, Value>> {
        let native = native_func(callee)?;
        let leaf = native.leaf?;
        if self.limits_due() {
            return None;
        }
        let mark = self.tuples.len();
        let mut result = {
            let within = InLeaf::new(self);
            leaf(within.0, args)
        };
        if self.tuples.len() != mark || result.as_ref().is_ok_and(crate::bind::is_marker) {
            result = several(self, mark, args, result);
        }
        match result {
            Ok(ref mut value) => {
                // SAFETY: `value` is forgotten.
                let taken = unsafe { lumen_vm::value::take_words(value) };
                std::mem::forget(result);
                Some(Ok(taken))
            }
            Err(_) if std::mem::take(&mut self.postponed) => None,
            Err(e) => Some(Err(self.native_failed(native.name, e))),
        }
    }

    /// The error `e` of the native `f`, which may only stand for the script being suspended in a call of it.
    fn native_ended(&mut self, th: &mut VmThread, f: Option<Gc<Obj>>, name: &str, e: LuauError) -> Value {
        if th.suspending() {
            self.give_up(th, f);
            return e.value;
        }
        self.native_failed(name, e)
    }

    /// The value thrown for error `e` of native `name`, noting where it was raised.
    fn native_failed(&mut self, name: &str, e: crate::LuauError) -> Value {
        if e.kind != ErrKind::Passing {
            self.trace.clear();
            self.trace.push(format!("[C] function {name}"));
            self.trace_native = true;
        }
        self.err_kind = e.kind;
        e.value
    }
}

fn native_entry<N: lumen_bind::Native<crate::bind::Luau>>(name: &'static str) -> Value {
    crate::obj::new_entry(name, <crate::bind::Luau as lumen_bind::Host>::entry::<N>(), Vec::new())
}

/// `start(co, ...)`, then each finalizer the coroutine `co` left (protected; an error ends the
/// chain), then the stored result.
pub fn finishing_proto(name: &str, vararg: bool, start: Value) -> Rc<Proto<Runtime>> {
    finishing(name, Some(vararg), start)
}

/// `coroutine.resume` / `coroutine.close`: as [`finishing_proto`], but `start` gets the arguments
/// as they were passed, so that it can tell a missing one. It returns the results, or `nil` and `co` when
/// there are finalizers to run.
fn library_proto(name: &str, start: Value) -> Rc<Proto<Runtime>> {
    finishing(name, None, start)
}

fn finishing(name: &str, after_co: Option<bool>, start: Value) -> Rc<Proto<Runtime>> {
    use crate::stdlib::coroutine as co;
    let mut b = Builder::<Runtime>::new(name, u8::from(after_co.is_some()), after_co.unwrap_or(true));
    let k_start = b.konst(start);
    let k_next = b.konst(native_entry::<co::finish_next::Op>("finalize"));
    let k_err = b.konst(native_entry::<co::finish_error::Op>("finalize"));
    let k_res = b.konst(native_entry::<co::finish_result::Op>("finalize"));
    b.load_k(1, k_start);
    match after_co {
        None => {
            b.abc(Op::Varargs, 2, 0, 0);
            b.abc(Op::Call, 1, 0, 0);
            let waits = b.jump(Op::JumpIfNil, 1);
            b.abc(Op::Return, 1, 0, 0);
            b.here(waits).expect("short branch");
            b.abc(Op::Move, 0, 2, 0);
        }
        Some(vararg) => {
            b.abc(Op::Move, 2, 0, 0);
            if vararg {
                b.abc(Op::Varargs, 3, 0, 0);
                b.abc(Op::Call, 1, 0, 1);
            } else {
                b.abc(Op::Call, 1, 2, 1);
            }
        }
    }
    let top = b.pc();
    b.load_k(1, k_next);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 0);
    let done = b.jump(Op::JumpIfNot, 1);
    let catch = b.jump(Op::PushHandler, 2);
    b.abc(Op::Call, 2, 0, 1);
    b.abc(Op::PopHandler, 0, 0, 0);
    b.jump_to(Op::JumpBack, 0, None, top).expect("short branch");
    b.here(catch).expect("short branch");
    b.abc(Op::Move, 5, 2, 0);
    b.abc(Op::Move, 4, 0, 0);
    b.load_k(3, k_err);
    b.abc(Op::Call, 3, 3, 1);
    b.jump_to(Op::JumpBack, 0, None, top).expect("short branch");
    b.here(done).expect("short branch");
    b.load_k(1, k_res);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 0);
    b.abc(Op::Return, 1, 0, 0);
    b.reserve(6);
    finish(b)
}

impl LibProtos {
    pub(crate) fn all(&self) -> [&Rc<Proto<Runtime>>; 5] {
        [&self.pcall, &self.xpcall, &self.tramp, &self.co_resume, &self.co_close]
    }
}

/// The natives that the prototypes of [`LibProtos`] call.
pub(crate) fn built_in_natives() -> impl Iterator<Item = crate::obj::BoundFn> {
    use crate::bind::Luau;
    use crate::stdlib::coroutine as co;
    use lumen_bind::Host;
    [
        Luau::entry::<pcall_missing::Op>(),
        Luau::entry::<xpcall_check::Op>(),
        Luau::entry::<co::resume_start::Op>(),
        Luau::entry::<co::close_start::Op>(),
        Luau::entry::<co::finish_next::Op>(),
        Luau::entry::<co::finish_error::Op>(),
        Luau::entry::<co::finish_result::Op>(),
    ]
    .into_iter()
}

impl Default for LibProtos {
    fn default() -> Self {
        LibProtos::new()
    }
}

/// The bytes of `p` and the functions made in it.
fn tree_bytes(p: &Proto<Runtime>) -> usize {
    p.bytes() + p.protos.iter().map(|p| tree_bytes(p)).sum::<usize>()
}

/// Compile a parsed chunk.
pub(crate) fn compile_body(
    body: Rc<crate::ast::FuncBody>, chunk: &str, opts: &crate::compile::Options,
) -> Result<Rc<Proto<Runtime>>, crate::compile::CompileError> {
    crate::ir::Lowered::new(body, chunk, opts)?.bytecode()
}

/// A function object running `proto` with `upvals` in environment `env`.
pub fn new_function(proto: Rc<Proto<Runtime>>, upvals: Vec<Value>, env: Option<Gc<Obj>>) -> Value {
    Value::Function(alloc(ObjKind::Closure(LuauFn::new(Closure::new(proto, upvals.into_boxed_slice()), env))))
}

/// Install `pcall` and `xpcall`.
pub fn open_protected(rt: &mut Runtime) {
    let lib = rt.lib.as_ref().expect("built-ins");
    let (p, x) = (lib.pcall.clone(), lib.xpcall.clone());
    rt.set_global("pcall", new_function(p, Vec::new(), None));
    rt.set_global("xpcall", new_function(x, Vec::new(), None));
}

/// Install the bytecode `coroutine.resume` and `coroutine.close`.
pub fn open_coroutine(rt: &mut Runtime) {
    let lib = rt.lib.as_ref().expect("built-ins");
    let (r, c) = (lib.co_resume.clone(), lib.co_close.clone());
    if let Value::Table(t) = rt.get_global("coroutine") {
        let mut t = crate::obj::table_mut(&t);
        t.set_str("resume", new_function(r, Vec::new(), None));
        t.set_str("close", new_function(c, Vec::new(), None));
    }
}

impl Runtime {
    /// `luaL_sandbox` then `luaL_sandboxthread`: the library tables, the built-in metatables and
    /// the global table become read-only, and scripts get a fresh writable global table that
    /// reads through to it (`_G` is the new table).
    pub fn sandbox(&mut self) {
        let libs = table(&self.globals).entries();
        for (_, v) in libs {
            if let Value::Table(t) = v {
                table_mut(&t).readonly = true;
            }
        }
        for m in self.type_meta.iter().flatten() {
            if let ObjKind::Table(t) = &mut m.borrow_mut().kind {
                t.readonly = true;
            }
        }
        table_mut(&self.globals).readonly = true;
        table_mut(&self.globals).safeenv = true;
        let mut mt = Table::new();
        mt.set_str("__index", Value::Table(self.globals.clone()));
        mt.readonly = true;
        let mut g = Table::new();
        g.meta = Some(crate::obj::alloc(ObjKind::Table(mt)));
        let Value::Table(g) = crate::obj::new_table(g) else { unreachable!() };
        self.globals = g.clone();
        table_mut(&g).set_str("_G", Value::Table(g.clone()));
        table_mut(&g).safeenv = true;
    }
}

// ---- errors, positions, traces -------------------------------------------------------------------

impl Runtime {
    /// The thread the loop runs on now.
    #[inline]
    pub(crate) fn thread(&self) -> &VmThread {
        // SAFETY: `th` is the live current thread (the main one or a resumed coroutine's).
        unsafe { &*self.th }
    }

    #[inline]
    pub(crate) fn thread_mut(&mut self) -> &mut VmThread {
        // SAFETY: as for `thread`; natives run while the loop does not touch the thread.
        unsafe { &mut *self.th }
    }

    /// An error from a native or an operation, as the value the loop throws.
    #[inline]
    fn raise(&mut self, e: LuauError) -> Value {
        if e.kind != ErrKind::Passing {
            self.trace.clear();
        }
        self.err_kind = e.kind;
        e.value
    }

    #[inline]
    fn lr<T>(&mut self, r: LResult<T>) -> Result<T, Value> {
        r.map_err(|e| self.raise(e))
    }

    /// The frames of the running thread, innermost first.
    pub fn frames(&self) -> Vec<FrameRef<'_>> {
        frames_of(self.thread())
    }

    /// Compile `src` as a function in the current global environment.
    pub fn load(&mut self, src: &[u8], chunk: &str) -> LResult<Value> {
        let _in = self.enter();
        let live_globals = !table(&self.globals).safeenv;
        let options = crate::compile::Options { live_globals, ..self.compile_opts.clone() };
        let p = self.compile_with(src, chunk, &options)?;
        Ok(self.load_proto(
            p,
            #[cfg(feature = "jit")]
            None,
        ))
    }

    /// Compile `src` to its main prototype without loading it.
    pub fn compile_proto(&mut self, src: &[u8], chunk: &str) -> LResult<Rc<Proto<Runtime>>> {
        let _in = self.enter();
        self.compile_with(src, chunk, &self.compile_opts.clone())
    }

    /// Make no native code from here on if `src` names `debug.getlocal`.
    fn note_getlocal(&mut self, src: &[u8]) {
        self.reads_locals |= self.compile_opts.lua_syntax && src.windows(8).any(|w| w == b"getlocal");
    }

    fn compile_with(&mut self, src: &[u8], chunk: &str, options: &crate::compile::Options) -> LResult<Rc<Proto<Runtime>>> {
        let failed = |e: crate::compile::CompileError| compile_error(chunk, e.line, &e.msg);
        self.room_for_source(src.len())?;
        let body = crate::parser::parse_as(src, chunk, options.lua_syntax).map_err(|e| compile_error(chunk, e.line, &e.msg))?;
        self.note_getlocal(src);
        let lowered = crate::ir::Lowered::new(body, chunk, options).map_err(failed)?;
        self.room_for_code(lowered.instructions())?;
        let interned = InternScope::new(&self.names);
        let p = lowered.bytecode().map_err(failed)?;
        drop(interned);
        lumen_vm::footprint::count(tree_bytes(&p));
        Ok(p)
    }

    /// Compile `src` to a bytecode image (AOT-BC).
    pub fn compile_image(&mut self, src: &[u8], chunk: &str) -> LResult<Vec<u8>> {
        let p = self.compile_proto(src, chunk)?;
        crate::image::encode(&p, chunk).map_err(LuauError::rt)
    }

    /// Load a bytecode image as a function in the current global environment; also returns
    /// the chunk name it was compiled under.
    pub fn load_image(&mut self, bytes: &[u8]) -> LResult<(Value, String)> {
        let _in = self.enter();
        #[cfg(feature = "jit")]
        let (bc, native) = match lumen_vm::bytecode::jit::aot::parts(bytes) {
            Ok((lumen_common::aot::Language::Luau, bc, meta)) => (bc, Some((bytes, meta))),
            Ok(_) => return Err(LuauError::rt("not a Luau image")),
            Err(_) => (bytes, None),
        };
        #[cfg(not(feature = "jit"))]
        let bc = bytes;
        let interned = InternScope::new(&self.names);
        let (p, chunk) = crate::image::decode(bc).map_err(LuauError::rt)?;
        drop(interned);
        lumen_vm::footprint::count(tree_bytes(&p));
        let function = self.load_proto(
            p,
            #[cfg(feature = "jit")]
            native,
        );
        Ok((function, chunk))
    }

    /// Compile `src` to a native image (AOT-MC); also the functions left to the interpreter
    /// and the JIT. No image when no function compiled.
    #[cfg(feature = "jit")]
    pub fn compile_native_image(&mut self, src: &[u8], chunk: &str) -> LResult<(Option<Vec<u8>>, Vec<(String, String)>)> {
        use lumen_vm::bytecode::jit::aot;
        let bc = self.compile_image(src, chunk)?;
        let interned = InternScope::new(&self.names);
        let a = crate::image::decode(&bc).map_err(LuauError::rt)?.0;
        let b = crate::image::decode(&bc).map_err(LuauError::rt)?.0;
        drop(interned);
        self.prepare_prototype(&a);
        self.prepare_prototype(&b);
        let (fp, version) = (crate::image::fingerprint(), crate::image::lumen_version());
        aot::encode(self, lumen_common::aot::Language::Luau, version, fp, &bc, &aot::tree(&a), &aot::tree(&b)).map_err(LuauError::rt)
    }

    /// Honor eager compilation on load where available, including nested functions.
    ///
    /// Under a tick budget scripts do not get to choose it: compiling ahead takes far longer than
    /// the source text costs in ticks. Hot functions still compile, beside the script.
    fn prepare_prototype(&mut self, p: &Proto<Runtime>) {
        #[cfg(feature = "jit")]
        if apply_hints(p, self.native_all, self.ticks.is_none()) {
            bc::jit::compile_now(self, p);
        }
        #[cfg(not(feature = "jit"))]
        apply_hints(p, false, true);
        for child in p.protos.iter() {
            self.prepare_prototype(child);
        }
    }

    /// `env` may now change behind the imports resolved from it.
    pub(crate) fn unsafe_env(&mut self, env: &Gc<Obj>) {
        table_mut(env).safeenv = false;
        self.envs_moved = true;
    }

    /// A compiled or decoded main prototype as a function in the current global environment.
    fn load_proto(
        &mut self,
        mut p: Rc<Proto<Runtime>>,
        #[cfg(feature = "jit")] native: Option<(&[u8], &[u8])>,
    ) -> Value {
        let env = self.globals.clone();
        if table(&env).safeenv {
            self.resolve_imports(&mut p, &env);
        }
        self.prepare_prototype(&p);
        #[cfg(feature = "jit")]
        if let Some((image, meta)) = native {
            let protos = lumen_vm::bytecode::jit::aot::tree(&p);
            let (fp, version) = (crate::image::fingerprint(), crate::image::lumen_version());
            lumen_vm::bytecode::jit::aot::install(self, &protos, image, meta, version, fp);
        }
        lumen_vm::bytecode::debug::loaded(self, &p);
        // The only upvalue a chunk can have is the `_ENV` that it assigns.
        let mut upvals = Vec::new();
        if p.nupvals > 0 {
            self.unsafe_env(&env);
            upvals.push(self.new_cell(Value::Table(env.clone())));
        }
        new_function(p, upvals, Some(env))
    }

    /// Resolve the chunk's imports into their cache constants, as `luau_load` does for a safe
    /// environment (`resolveImportSafe`: errors and `nil` links give `nil`).
    fn resolve_imports(&mut self, p: &mut Rc<Proto<Runtime>>, env: &Gc<Obj>) {
        // Children first, then each distinct import of the prototype, as `luau_load` meets them.
        fn imports(p: &Proto<Runtime>) -> Vec<(usize, usize)> {
            let mut out: Vec<(usize, usize)> = Vec::new();
            for (_, i) in p.insns() {
                if i.opcode() == extops::GET_IMPORT && !out.iter().any(|&(k, _)| k == i.aux as usize) {
                    out.push((i.aux as usize, i.c()));
                }
            }
            out
        }
        fn collect(p: &Proto<Runtime>, out: &mut Vec<Vec<Value>>) {
            for q in p.protos.iter() {
                collect(q, out);
            }
            for (k, n) in imports(p) {
                out.push(p.consts[k + 1..=k + n].to_vec());
            }
        }
        fn write(p: &mut Rc<Proto<Runtime>>, vals: &mut impl Iterator<Item = Value>) {
            let Some(p) = Rc::get_mut(p) else { return };
            for q in p.protos.iter_mut() {
                write(q, vals);
            }
            for (k, _) in imports(p) {
                p.consts[k] = vals.next().unwrap_or_default();
            }
        }
        let mut found = Vec::new();
        collect(p, &mut found);
        let vals: Vec<Value> = found
            .into_iter()
            .map(|names| {
                let mut v = Value::Table(env.clone());
                for n in &names {
                    v = match ops::index(self, &v, n) {
                        Ok(Value::Nil) | Err(_) => return Value::Nil,
                        Ok(x) => x,
                    };
                }
                v
            })
            .collect();
        write(p, &mut vals.into_iter());
    }

    /// Run `f(args...)` as the main thread: one that `coroutine.running()` returns, as in upstream's
    /// command line. A yield out of it is an error.
    pub fn run_main(&mut self, f: Value, args: &[Value]) -> LResult<Vec<Value>> {
        self.run_main_with(f, args, |rt| {
            let message = if rt.paused { "out of ticks" } else { "thread yielded unexpectedly" };
            Err(LuauError::thrown(Value::str(message)))
        })
    }

    /// [`Runtime::run_main`], calling `on_yield` each time the script yields or is out of ticks (with
    /// the main thread suspended, so its frames can be inspected) and then resuming it with no values.
    pub fn run_main_with(
        &mut self,
        f: Value,
        args: &[Value],
        mut on_yield: impl FnMut(&mut Runtime) -> LResult<()>,
    ) -> LResult<Vec<Value>> {
        let _in = self.enter();
        let co = new_coroutine(f);
        let Value::Thread(g) = &co else { unreachable!() };
        let prev = self.main_co.replace(g.clone());
        // A native of a script that has to pause may be what runs this one.
        let paused = std::mem::take(&mut self.paused);
        let mut r = resume_pausable(self, g, args, true);
        while r.is_ok() && co_status(g) == CoStatus::Suspended {
            if let Err(e) = on_yield(self) {
                self.main_co = prev;
                self.paused = paused;
                return Err(e);
            }
            r = resume_pausable(self, g, &[], true);
        }
        self.main_co = prev;
        self.paused = paused;
        r.map_err(LuauError::thrown)
    }

    /// The suspended main thread's frames (function, line), innermost first, for an
    /// [`Runtime::run_main_with`] callback.
    pub fn main_frames(&self) -> Vec<(Value, u32)> {
        let Some(g) = &self.main_co else { return Vec::new() };
        match &g.borrow().kind {
            ObjKind::Thread(t) => t.th.as_ref().map_or_else(Vec::new, |th| {
                frames_of(th).iter().map(|f| (f.func.clone(), f.line())).collect()
            }),
            _ => Vec::new(),
        }
    }
}

/// A frame of a thread: the function value, its closure and the instruction it runs.
pub struct FrameRef<'a> {
    pub func: Value,
    pub cl: &'a Closure<Runtime>,
    pub pc: usize,
}

impl FrameRef<'_> {
    pub fn line(&self) -> u32 {
        self.cl.proto.line_at(self.pc)
    }
    pub fn builtin(&self) -> bool {
        self.cl.proto.data.builtin
    }
}

/// The frames of `th`, innermost first (a running thread's innermost frame has its pc past
/// the instruction it runs).
pub fn frames_of(th: &VmThread) -> Vec<FrameRef<'_>> {
    let running = th.running();
    crate::work::values(th.depth());
    th.frames()
        .enumerate()
        .map(|(i, f)| FrameRef {
            func: th.slot(f.func).clone(),
            cl: f.closure,
            pc: if i == 0 && running { f.pc.saturating_sub(1) } else { f.pc },
        })
        .collect()
}

fn compile_error(chunk: &str, line: u32, msg: &str) -> LuauError {
    LuauError::thrown(Value::str(format!("{}:{line}: {msg}", chunk_id(chunk))))
}

/// The trace line of a frame (`lua_debugtrace`).
pub(crate) fn trace_line(p: &Proto<Runtime>, line: u32) -> String {
    let d = &p.data;
    let mut s = d.src.to_string();
    if !d.builtin && line > 0 {
        s += &format!(":{line}");
    }
    if !p.name.is_empty() && !d.main {
        s += " function ";
        s += &p.name;
    }
    s
}

/// `luaL_where(level)`: level 1 is the function that called the running native.
pub fn where_hook(rt: &Runtime, level: u32) -> String {
    if level == 0 {
        return String::new();
    }
    match rt.frames().get(level as usize - 1) {
        Some(f) if !f.builtin() => {
            let line = f.line();
            if line > 0 {
                format!("{}:{line}: ", f.cl.proto.data.src)
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

/// Run a Luau closure for `Runtime::call_into`, on the running thread above everything live.
pub fn call_hook(rt: &mut Runtime, f: &Value, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    nested(rt, |rt, th| {
        let rets = bc::call(rt, th, f.clone(), args)?;
        out.extend_from_slice(th.rets(rets));
        th.pop_rets(rets);
        Ok(())
    })
}

/// [`call_hook`] for only the first result.
pub(crate) fn call_first(rt: &mut Runtime, f: &Value, args: &[Value]) -> LResult<Value> {
    nested(rt, |rt, th| bc::call1(rt, th, f.clone(), args))
}

/// Have `run` call a closure on the running thread.
#[inline(always)]
fn nested<R>(rt: &mut Runtime, run: impl FnOnce(&mut Runtime, &mut VmThread) -> Result<R, Value>) -> LResult<R> {
    rt.enter_ccall()?;
    let th = rt.th;
    let within = std::mem::replace(&mut rt.within, Within::Script);
    let operator = std::mem::replace(&mut rt.operator, false);
    let goes_on = within == Within::Step || operator && within == Within::Script;
    // SAFETY: `th` is the live current thread; nothing else uses it while the call runs.
    let on = unsafe { &mut *th };
    let r = if goes_on { bc::in_operator(rt, on, run) } else { run(rt, on) };
    rt.operator = operator;
    rt.within = within;
    rt.cnest -= 1;
    rt.th = th;
    r.map_err(|value| LuauError { value, kind: ErrKind::Passing })
}

// ---- coroutines ----------------------------------------------------------------------------------

pub fn new_coroutine(f: Value) -> Value {
    lumen_vm::footprint::count(lumen_vm::footprint::block(size_of::<crate::obj::Thread>()));
    Value::Thread(alloc(ObjKind::Thread(Box::new(crate::obj::Thread {
        func: f,
        status: CoStatus::Fresh,
        th: None,
        err: None,
        finalizers: Vec::new(),
        finishing: None,
        cont: None,
        dead_frames: Vec::new(),
        broken: false,
        paused: false,
        given: None,
        break_result: None,
    }))))
}

pub fn co_status(g: &Gc<Obj>) -> CoStatus {
    match &g.borrow().kind {
        ObjKind::Thread(t) => t.status,
        _ => CoStatus::Dead,
    }
}

/// `coroutine.status`.
pub fn co_status_name(rt: &Runtime, g: &Gc<Obj>) -> &'static str {
    match co_status(g) {
        CoStatus::Fresh | CoStatus::Suspended => "suspended",
        CoStatus::Dead => "dead",
        CoStatus::Active => {
            if rt.co_stack.last().is_some_and(|c| Gc::ptr_eq(c, g)) {
                "running"
            } else {
                "normal"
            }
        }
    }
}

/// Resume coroutine `g` with `args`: its yielded or returned values, or the error that killed
/// it (also for a coroutine that cannot be resumed: `cannot resume dead coroutine`).
///
/// It runs until it yields by itself: [`Script::resume`](crate::Script::resume) also stops when the
/// budget is spent.
pub fn resume(rt: &mut Runtime, g: &Gc<Obj>, args: &[Value]) -> Result<Vec<Value>, Value> {
    resume_pausable(rt, g, args, false)
}

/// The runtime while a native runs that must not collect.
struct InLeaf<'a>(&'a mut Runtime);

impl<'a> InLeaf<'a> {
    #[inline]
    fn new(rt: &'a mut Runtime) -> Self {
        (rt.in_leaf, rt.postponed) = (true, false);
        InLeaf(rt)
    }
}

impl Drop for InLeaf<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.in_leaf = false;
    }
}

/// The runtime while a coroutine runs. The one that resumed it is back when this is dropped, also when a
/// native panics.
struct Running<'a> {
    rt: &'a mut Runtime,
    within: Within,
}

impl<'a> Running<'a> {
    fn new(rt: &'a mut Runtime, g: &Gc<Obj>, th: &mut VmThread) -> Self {
        rt.cnest += 1;
        rt.resumers.push(std::mem::replace(&mut rt.th, th));
        rt.co_stack.push(g.clone());
        let within = std::mem::replace(&mut rt.within, Within::Script);
        Running { rt, within }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let rt = &mut *self.rt;
        rt.within = self.within;
        rt.th = rt.resumers.pop().expect("the thread that resumed");
        rt.co_stack.pop();
        rt.cnest -= 1;
    }
}

/// Run `th` of a coroutine of `func`, or go on with it after the yield that `cont` is for.
fn run_coroutine(
    rt: &mut Runtime,
    th: &mut VmThread,
    status: CoStatus,
    func: Value,
    cont: Option<crate::runtime::Continuation>,
    args: &[Value],
) -> Result<Exit<Value>, Value> {
    if status == CoStatus::Fresh {
        let f = match &func {
            Value::Function(fg) if matches!(&fg.borrow().kind, ObjKind::Native(_)) => {
                let tramp = rt.lib.as_ref().expect("built-ins").tramp.clone();
                new_function(tramp, vec![func.clone()], None)
            }
            _ => func,
        };
        match th.prepare(rt, f, args) {
            Ok(()) => bc::run(rt, th, None),
            Err(e) => Err(e),
        }
    } else {
        match rt.pending_resume_error.take() {
            Some(e) => {
                rt.err_kind = ErrKind::Thrown;
                bc::run(rt, th, Some(e))
            }
            None => match cont.map(|c| c.go_on(rt, args)) {
                Some(Err(e)) => {
                    rt.err_kind = e.kind;
                    bc::run(rt, th, Some(e.value))
                }
                Some(Ok(vals)) => {
                    if std::mem::take(&mut rt.yield_req) {
                        // The continuation suspended again (a resumed coroutine broke again).
                        rt.yielded = vals;
                        Ok(Exit::Suspend(Suspend::Yield(Value::Nil)))
                    } else {
                        th.deliver_resume(&vals);
                        bc::run(rt, th, None)
                    }
                }
                None => {
                    th.deliver_resume(args);
                    bc::run(rt, th, None)
                }
            },
        }
    }
}

/// [`resume`], where the coroutine may also pause when the budget is spent, if `pausable`: the caller
/// then takes care of that ([`debugger::is_paused`](crate::debugger::is_paused)).
pub(crate) fn resume_pausable(rt: &mut Runtime, g: &Gc<Obj>, args: &[Value], pausable: bool) -> Result<Vec<Value>, Value> {
    resume_into(rt, g, args, pausable).map(|()| std::mem::take(&mut rt.yielded))
}

/// How many threads of ended coroutines are kept, and the most bytes that one of them has.
const SPARE_THREADS: usize = 8;
const SPARE_BYTES: usize = 8 << 10;

/// [`resume_pausable`] with the values in [`Runtime::yielded`], where they must not stay.
pub(crate) fn resume_into(rt: &mut Runtime, g: &Gc<Obj>, args: &[Value], pausable: bool) -> Result<(), Value> {
    let _in = rt.enter();
    let (status, func, th, cont, was_broken, given) = {
        let mut o = g.borrow_mut();
        let ObjKind::Thread(t) = &mut o.kind else {
            return Err(Value::str("cannot resume non-coroutine"));
        };
        let s = t.status;
        if !matches!(s, CoStatus::Fresh | CoStatus::Suspended) {
            drop(o);
            return Err(Value::str(format!("cannot resume {} coroutine", co_status_name(rt, g))));
        }
        // `resume_start`: the coroutine continues the resumer's count of calls from Rust.
        if rt.cnest >= MAX_NATIVE_DEPTH || lumen_common::stack::exhausted() {
            return Err(Value::str("C stack overflow"));
        }
        t.status = CoStatus::Active;
        (s, t.func.clone(), t.th.take(), t.cont.take(), std::mem::take(&mut t.broken), t.given.take())
    };
    let args = given.as_deref().unwrap_or(args);
    let mut th = th.or_else(|| rt.spare.pop()).unwrap_or_else(|| {
        let mut t = Box::new(VmThread::new());
        lumen_vm::footprint::count(t.bytes());
        t.set_yieldable(true);
        t.set_max_depth(MAX_CALLS);
        t
    });
    th.set_pausable(pausable);
    rt.paused = false;
    rt.dead_frames.clear();
    let running = Running::new(&mut *rt, g, &mut th);
    let r = run_coroutine(running.rt, &mut th, status, func, cont, args);
    drop(running);
    let cont = rt.yield_cont.take();
    let by = std::mem::take(&mut rt.break_yield);
    let suspended = matches!(r, Ok(Exit::Suspend(Suspend::Yield(_))));
    rt.paused |= suspended && th.paused();
    let broke = suspended && (th.suspended_in_debugger() || by || rt.paused);
    let (status, res) = match r {
        Ok(Exit::Return(n)) => {
            rt.yielded.clear();
            rt.yielded.extend((th.top() - n..th.top()).map(|i| th.slot(i).clone()));
            (CoStatus::Dead, Ok(()))
        }
        Ok(Exit::Suspend(Suspend::Yield(_))) => (CoStatus::Suspended, Ok(())),
        Ok(Exit::Suspend(_)) => (CoStatus::Dead, Err(Value::str("unexpected suspension"))),
        Err(e) => (CoStatus::Dead, Err(e)),
    };
    let mut o = g.borrow_mut();
    if let ObjKind::Thread(t) = &mut o.kind {
        t.status = status;
        t.broken = broke;
        t.paused = broke && rt.paused;
        if was_broken {
            t.break_result = Some(res.clone().map(|()| rt.yielded.clone()));
        }
        if status == CoStatus::Suspended {
            t.th = Some(th);
            t.cont = cont;
        } else {
            if let Err(e) = &res {
                rt.yielded.clear();
                t.err = Some(e.clone());
                t.dead_frames = std::mem::take(&mut rt.dead_frames);
            }
            if rt.spare.len() < SPARE_THREADS && th.bytes() <= SPARE_BYTES {
                th.renew();
                rt.spare.push(th);
            } else {
                th.reset();
            }
        }
    }
    res
}

/// `coroutine.close`: `Ok(None)` closed cleanly, `Ok(Some(err))` it had died with `err`.
pub fn close(rt: &Runtime, g: &Gc<Obj>) -> LResult<Option<Value>> {
    let st = co_status(g);
    if st == CoStatus::Active {
        return Err(LuauError::rt(format!("cannot close {} coroutine", co_status_name(rt, g))));
    }
    let mut o = g.borrow_mut();
    let ObjKind::Thread(t) = &mut o.kind else { return Ok(None) };
    let had_th = t.th.take();
    let err = t.err.take();
    t.status = CoStatus::Dead;
    drop(o);
    drop(had_th);
    Ok(err)
}

// ---- the language --------------------------------------------------------------------------------

#[inline(always)]
fn env_of(cl: &Closure<Runtime>) -> Option<&Gc<Obj>> {
    // SAFETY: every closure the loop runs is a `LuauFn`'s.
    unsafe { LuauFn::of(cl) }.env.as_ref()
}

/// [`Runtime::leaf_op`] for native code.
///
/// # Safety
/// As [`lumen_vm::bytecode::jit::ExtLeaf`].
#[cfg(feature = "jit")]
unsafe extern "C" fn native_leaf_op(rt: *mut u8, p: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let (code, pc) = (&(*p.cast::<Proto<Runtime>>()).code, pc as usize);
    let len = extops::ext_len(code[pc] as u8);
    let i = bc::Insn { word: code[pc], aux: if len > 1 { code[pc + 1] } else { 0 }, aux2: 0, len: len as u8 };
    !(*rt.cast::<Runtime>()).leaf_op(&(*p.cast::<Proto<Runtime>>()).consts, &i, regs.cast()) as u32
}

impl Runtime {
    /// Run the instruction `i` on the registers `r` when it needs no frame, runs no script, collects
    /// nothing and does not fail: whether it did, or nothing changed.
    ///
    /// # Safety
    /// `r` has the registers of `i`, and `consts` its constants.
    #[inline]
    unsafe fn leaf_op(&mut self, consts: &[Value], i: &bc::Insn, r: *mut Value) -> bool {
        match i.opcode() {
            extops::NEW_TABLE => {
                let Some(table) = self.quick_table((i.aux >> 16) as usize, (i.aux & 0xffff) as usize) else { return false };
                (*r.add(i.a())).put(Value::Table(table));
                true
            }
            extops::NEW_FIELDS => {
                let Some(pattern) = seen_table(&consts[i.aux as usize]) else { return false };
                let Some(table) = self.quick_fields(pattern, std::slice::from_raw_parts(r.add(i.b()), 2 * i.c())) else { return false };
                (*r.add(i.a())).put(Value::Table(table));
                true
            }
            extops::SET_LIST => {
                if i.c() == 0 {
                    return false;
                }
                let Some(t) = free_table(&*r.add(i.a())) else { return false };
                t.put_list(i.aux as usize, std::slice::from_raw_parts(r.add(i.b()), i.c() - 1))
            }
            extops::TO_STRING => {
                let from = &*r.add(i.b());
                if !matches!(from, Value::Str(_)) {
                    return false;
                }
                (*r.add(i.a())).put(from.clone());
                true
            }
            _ => false,
        }
    }

    fn env_value(&self, cl: &Closure<Runtime>) -> Value {
        Value::Table(env_of(cl).cloned().unwrap_or_else(|| self.globals.clone()))
    }

    /// Do what an instruction does with `run`, where the function that `run` calls last is one that it can be
    /// finished after ([`Lang::finish_operator`]).
    #[inline(always)]
    fn operator<T>(&mut self, th: &mut VmThread, run: impl FnOnce(&mut Self) -> LResult<T>) -> Result<T, Value> {
        self.th = th;
        self.operator = true;
        let r = run(self);
        self.operator = false;
        self.lr(r)
    }

    /// Of the values `vals`, their concatenation.
    fn concat_values(&mut self, th: &mut VmThread, vals: &[Value]) -> Result<Value, Value> {
        let r = self.operator(th, |rt| ops::concat_all(rt, vals));
        if let Ok(Value::Str(s)) = &r {
            self.gc_debt(s.len());
        }
        r
    }

    /// What the path of `names` leads to from `v`.
    fn import(&mut self, th: &mut VmThread, mut v: Value, names: &[Value]) -> Result<Value, Value> {
        for (i, n) in names.iter().enumerate() {
            v = match self.get_index_fast(&v, n) {
                Some(x) => x,
                None => self.operator(th, |rt| {
                    let r = ops::index(rt, &v, n);
                    rt.operator_left(names.len() - 1 - i, r)
                })?,
            };
        }
        Ok(v)
    }

    /// Have the generic `for` with its state at slot `a` run with what an `__iter` gave.
    fn iterate_with(&mut self, th: &mut VmThread, a: usize, mut given: impl Iterator<Item = Value>) -> Result<(), Value> {
        let g = given.next().unwrap_or_default();
        if g.is_nil() {
            return Err(self.raise(LuauError::rt("attempt to call a nil value")));
        }
        for (i, v) in [g, given.next().unwrap_or_default(), given.next().unwrap_or_default()].into_iter().enumerate() {
            th.set_slot(a + i, v);
        }
        Ok(())
    }

    /// The method `name` of `obj`, which is `method`.
    fn method_of(&self, obj: &Value, name: &Value, method: Value) -> LResult<Value> {
        if method.is_nil() { Err(self.method_error(obj, name)) } else { Ok(method) }
    }

    fn method_error(&self, obj: &Value, name: &Value) -> LuauError {
        let n = match name {
            Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
            v => ops::default_tostring(v),
        };
        LuauError::rt(format!(
            "attempt to call missing method '{n}' of {}",
            ops::type_name(self, obj)
        ))
    }

    fn iter_error(&self, v: &Value) -> LuauError {
        LuauError::rt(format!("attempt to iterate over a {} value", ops::type_name(self, v)))
    }

    #[inline]
    fn is_native(v: &Value, f: &Option<Gc<Obj>>) -> bool {
        matches!((v, f), (Value::Function(a), Some(b)) if Gc::ptr_eq(a, b))
    }
}

/// Write the loop variables of a generic `for` (`vals`, then nils up to `nv`).
fn put_vars(th: &mut VmThread, a: usize, nv: usize, vals: [Value; 2]) {
    let [k, v] = vals;
    th.set_slot(a + 3, k);
    if nv >= 2 {
        th.set_slot(a + 4, v);
    }
    for i in 2..nv {
        th.set_slot(a + 3 + i, Value::Nil);
    }
}

/// From a function handle to its `ObjKind` discriminant.
#[cfg(feature = "jit")]
fn kind_offset() -> i32 {
    (GcBox::<Obj>::VALUE_OFFSET + std::mem::offset_of!(Obj, kind)) as i32
}

/// From a function handle to the closure of a Luau function (`ObjKind::Closure`, `repr(u8)`).
#[cfg(feature = "jit")]
fn closure_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        f: LuauFn,
    }
    kind_offset() + (std::mem::offset_of!(Variant, f) + std::mem::offset_of!(LuauFn, cl)) as i32
}

/// From a table handle to its `Table` (`ObjKind::Table`, `repr(u8)`).
#[cfg(feature = "jit")]
fn table_offset() -> i32 {
    #[repr(C)]
    struct Variant {
        tag: u8,
        t: Table,
    }
    kind_offset() + std::mem::offset_of!(Variant, t) as i32
}

#[cfg(feature = "jit")]
fn arr_offset() -> i32 {
    table_offset() + crate::table::JIT_ARR as i32
}

#[cfg(feature = "jit")]
fn meta_offset() -> i32 {
    table_offset() + crate::table::JIT_META as i32
}

#[cfg(feature = "jit")]
fn readonly_offset() -> i32 {
    table_offset() + crate::table::JIT_READONLY as i32
}

#[cfg(feature = "jit")]
fn nodes_ptr_offset() -> i32 {
    table_offset() + crate::table::JIT_NODES as i32 + vec_layout().0
}

#[cfg(feature = "jit")]
fn nodes_len_offset() -> i32 {
    table_offset() + crate::table::JIT_NODES as i32 + vec_layout().1
}

#[cfg(feature = "jit")]
fn tm_absent_offset() -> i32 {
    table_offset() + crate::table::JIT_TM_ABSENT as i32
}

#[cfg(feature = "jit")]
fn borrow_offset() -> i32 {
    GcBox::<Obj>::BORROW_OFFSET as i32
}

#[cfg(feature = "jit")]
const NO_META: Zero = Zero {
    offset: meta_offset,
    width: Width::U64,
};

/// `#t` for native code: called on a table handle with no mutable borrow live.
#[cfg(feature = "jit")]
unsafe extern "C" fn jit_len(h: *const u8) -> i64 {
    let b = &*(h as *const GcBox<Obj>);
    match &(*b.as_ptr()).kind {
        ObjKind::Table(t) => t.len() as i64,
        _ => -1,
    }
}

/// From a cell handle to the cell's value (measured: `ObjKind::Upval`'s field placement).
#[cfg(feature = "jit")]
fn cell_offset() -> i32 {
    let cell = Value::Userdata(alloc(ObjKind::Upval(Upval { value: Value::Nil })));
    let Value::Userdata(g) = &cell else { unreachable!() };
    let handle = Gc::as_ptr(g) as usize;
    // SAFETY: nothing else references the fresh cell.
    let ObjKind::Upval(u) = (unsafe { &payload(g).kind }) else { unreachable!() };
    (&u.value as *const Value as usize - handle) as i32
}

impl Lang for Runtime {
    type Value = Value;
    type Ic = Ic;
    type ProtoData = ProtoInfo;
    type JitView = ();
    type JitLook = ();

    const DYNAMIC_NUMBER_PARAMS: bool = true;
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 2,
        nil_tag: 0,
        null_tag: None,
        // Nil, booleans, numbers, vectors, light userdata.
        trivial: 1 << 0 | 1 << 1 | 1 << 2 | 1 << 3 | 1 << 8,
        truth: &[
            Truth::False,
            Truth::Bool,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
            Truth::True,
        ],
        kinds: &const { lumen_vm::bytecode::jit::tag_kinds(crate::value::KINDS) },
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
        // Strings (`StrCore`) and objects (`Gc`) both count in a saturating `u32` at the start of
        // the allocation their handle points to.
        rc: Some(RcSpec {
            tags: 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9 | 1 << 10 | 1 << 11 | 1 << 12,
            offset: 0,
            wide: false,
            sticky: true,
            quiet: false,
        }),
        // Upvalue cells are `Userdata` handles; `GetCell` / `GetUpvalCell` only ever see cells.
        cell: Some(CellSpec {
            tag: 7,
            offset: cell_offset,
            packed: None,
            kind: None,
            kind_class: lumen_vm::bytecode::jit::HEAP,
            class: lumen_vm::bytecode::jit::HEAP,
            relied: None,
        }),
        call: Some(CallSpec {
            tag: 6,
            kind: Some((kind_offset, 1)),
            closure: closure_offset,
        }),
        int_tag: None,
        num_ints: false,
        int_div: None,
        float_mod: Some(lumen_vm::bytecode::jit::FloatMod::Floored),
        // `vector`: tag 3, `z x y` in bytes 4..16 after the tag word (see `value::Vec3`).
        vector: Some(VecSpec {
            tag: 3,
            lanes: 0b1110,
            lanewise: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
            scaled: &[ArithOp::Mul, ArithOp::Div],
            neg: true,
        }),
    });

    #[cfg(feature = "jit")]
    const JIT_GLOBAL_TABLE: Option<fn() -> i32> = Some(|| std::mem::offset_of!(LuauFn, env) as i32);
    #[cfg(feature = "jit")]
    const JIT_TABLE: Option<TableSpec> = Some(TableSpec {
        tag: 5,
        borrow: Some(borrow_offset),
        write_ok: &[Zero {
            offset: readonly_offset,
            width: Width::U8,
        }],
        fresh_ok: &[NO_META],
        miss_ok: &[NO_META],
        array: Some(ArraySpec {
            vec: arr_offset,
            base: 1,
            words: PackFns::of::<LuauPack>(),
        }),
        len: Some(LenSpec {
            ok: &[NO_META],
            len: jit_len,
        }),
        field: Some(FieldSpec {
            entries: nodes_ptr_offset,
            count: nodes_len_offset,
            entry_size: crate::table::JIT_NODE_SIZE as i32,
            key: crate::table::JIT_NODE_KEY as i32,
            val: crate::table::JIT_NODE_VAL as i32,
            write_clear: &[Zero {
                offset: tm_absent_offset,
                width: Width::U8,
            }],
        }),
    });

    #[cfg(feature = "jit")]
    fn jit_ext(insn: &bc::Insn) -> ExtJit {
        let a = insn.a() as u8;
        let writes = match insn.opcode() {
            extops::GET_IMPORT => {
                return ExtJit::Known { dst: a, k: insn.aux, stale: std::mem::offset_of!(Runtime, envs_moved) };
            }
            extops::NEW_TABLE | extops::NEW_FIELDS | extops::TO_STRING => return ExtJit::Leaf { writes: Some((a, 1)), leaf: native_leaf_op },
            extops::SET_LIST => return ExtJit::Leaf { writes: None, leaf: native_leaf_op },
            extops::NEW_CLASS | extops::GET_UDATA_FIELD | extops::GET_ENV => Some((a, 1)),
            extops::GET_PRIVATE => Some((a, 2)),
            extops::CLASS_METHOD | extops::SET_PRIVATE | extops::DEFINE => None,
            _ => return ExtJit::Deopt,
        };
        ExtJit::Call { writes, branch: None }
    }

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        Value::Num(n)
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        Value::Bool(b)
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        v.is_plain()
    }
    #[inline(always)]
    fn loose(v: &Value) -> bool {
        v.is_loose()
    }
    #[inline(always)]
    fn give_back(v: &Value) {
        v.give_back();
    }
    #[inline(always)]
    fn share(v: &Value) -> bool {
        v.share();
        true
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        v.is_nil()
    }

    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        Some(match op {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
            ArithOp::Mul => a * b,
            ArithOp::Div => a / b,
            ArithOp::IDiv => ops::num_idiv(a, b),
            ArithOp::Mod => ops::num_mod(a, b),
            ArithOp::Pow => lumen_vm::bytecode::power(a, b),
        })
    }

    fn arith_slow(&mut self, th: &mut VmThread, op: ArithOp, a: Value, b: Value) -> Result<Value, Value> {
        let tm = match op {
            ArithOp::Add => Tm::Add,
            ArithOp::Sub => Tm::Sub,
            ArithOp::Mul => Tm::Mul,
            ArithOp::Div => Tm::Div,
            ArithOp::IDiv => Tm::IDiv,
            ArithOp::Mod => Tm::Mod,
            ArithOp::Pow => Tm::Pow,
        };
        self.operator(th, |rt| ops::arith(rt, tm, &a, &b))
    }

    const COUNTS: bool = true;

    fn counts_as(&self, v: &Value, _: bool) -> Option<f64> {
        match v {
            Value::Str(_) => ops::to_number_in(v, self.lua),
            _ => None,
        }
    }

    fn neg_slow(&mut self, th: &mut VmThread, a: Value) -> Result<Value, Value> {
        self.operator(th, |rt| ops::unm(rt, &a))
    }

    #[inline(always)]
    fn same_quick(a: &Value, b: &Value) -> Option<bool> {
        if a.tag() != b.tag() {
            return Some(false);
        }
        match (a, b) {
            (Value::Nil, _) => Some(true),
            (Value::Bool(a), Value::Bool(b)) => Some(a == b),
            (Value::Str(a), Value::Str(b)) if ByteStr::ptr_eq(a, b) => Some(true),
            (Value::Function(a), Value::Function(b)) => Some(Gc::ptr_eq(a, b)),
            _ => None,
        }
    }

    #[inline]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        match op {
            CmpOp::Eq | CmpOp::Ne => {
                let eq = if a.tag() != b.tag() {
                    false
                } else {
                    match (a, b) {
                        // `__eq` runs even for the same object (`luaV_equalval`).
                        (Value::Table(x), Value::Table(y)) if table(x).meta.is_none() => Gc::ptr_eq(x, y),
                        (Value::Table(_), Value::Table(_))
                        | (Value::Userdata(_), Value::Userdata(_))
                        | (Value::Object(_), Value::Object(_)) => return None,
                        _ => a.raw_eq(b),
                    }
                };
                Some(eq == (op == CmpOp::Eq))
            }
            _ => match (a, b) {
                (Value::Str(x), Value::Str(y)) => {
                    Some(match op {
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        _ => x >= y,
                    })
                }
                _ => None,
            },
        }
    }

    fn compare_slow(&mut self, th: &mut VmThread, op: CmpOp, a: Value, b: Value) -> Result<Value, Value> {
        self.compare_truth_slow(th, op, a, b).map(Value::Bool)
    }

    fn compare_truth_slow(&mut self, th: &mut VmThread, op: CmpOp, a: Value, b: Value) -> Result<bool, Value> {
        self.operator(th, |rt| match op {
            CmpOp::Eq => ops::eq(rt, &a, &b),
            CmpOp::Ne => ops::eq(rt, &a, &b).map(|t| !t),
            CmpOp::Lt => ops::lt(rt, &a, &b),
            CmpOp::Le => ops::le(rt, &a, &b),
            CmpOp::Gt => ops::lt(rt, &b, &a),
            CmpOp::Ge => ops::le(rt, &b, &a),
        })
    }

    #[inline]
    fn kind_of(&self, v: &Value) -> u8 {
        crate::value::KINDS[v.tag() as usize]
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        Some(v.truthy())
    }

    #[inline]
    fn len_fast(&mut self, v: &Value) -> Option<Value> {
        match v {
            Value::Str(s) => Some(Value::Num(s.len() as f64)),
            Value::Table(g) => {
                let t = table(g);
                if t.meta.is_none() {
                    Some(Value::Num(t.len() as f64))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn len_slow(&mut self, th: &mut VmThread, v: Value) -> Result<Value, Value> {
        self.operator(th, |rt| ops::len(rt, &v))
    }

    #[inline(always)]
    fn gc_step(&mut self) {
        self.gc_check();
    }

    const SAFEPOINTS: bool = true;
    const YIELD_AT_POLL: bool = true;

    fn finish_operator(&mut self, th: &mut VmThread, of: bc::Operator<'_, Self>, given: Vec<Value>) -> Result<Value, Value> {
        let (i, left) = (&of.insn, of.left as usize);
        let mut given = given.into_iter();
        if of.op == Some(Op::ForGenPrep) {
            return self.iterate_with(th, of.base + i.a(), given).map(|()| Value::Nil);
        }
        let v = given.next().unwrap_or_default();
        let Some(op) = of.op else {
            let v = match i.opcode() {
                extops::TO_STRING => self.operator(th, |rt| ops::made_text(rt, v)).map(Value::Str)?,
                extops::GET_IMPORT => {
                    let names = i.aux as usize + 1..=i.aux as usize + i.c();
                    let names = &of.proto.consts[names];
                    self.import(th, v, &names[names.len() - left..])?
                }
                _ => v,
            };
            th.set_slot(of.base + i.a(), v);
            return Ok(Value::Nil);
        };
        match op {
            Op::Concat => {
                let r = if left == 0 {
                    Ok(v)
                } else {
                    let mut vals: Vec<Value> = (0..left).map(|j| th.slot(of.base + i.b() + j).clone()).collect();
                    vals.push(v);
                    self.concat_values(th, &vals)
                };
                self.gc_check();
                r
            }
            Op::Len => self.operator(th, |rt| ops::made_len(rt, v)),
            Op::Method => {
                let obj = th.slot(of.base + i.b()).clone();
                self.operator(th, |rt| rt.method_of(&obj, &of.proto.consts[i.k()], v))
            }
            _ => Ok(match CmpOp::of(op) {
                Some(CmpOp::Ne) => Value::Bool(!v.truthy()),
                Some(_) => Value::Bool(v.truthy() != (left == ops::NEGATED as usize)),
                None => v,
            }),
        }
    }

    // Only chunks compiled with `Options::tail_calls` mark any call.
    const TAIL_NEST: u32 = 128;

    #[inline]
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        self.ticks.as_ref()
    }

    // A breakpoint set while the function runs (from a metamethod or a native it calls) patches
    // its bytecode in place, which a native activation already past its entry does not see:
    // with a debugger attached everything runs in the interpreter.
    #[cfg(feature = "jit")]
    fn jit_mode(&self) -> JitMode {
        if self.debug.attached() || self.reads_locals {
            JitMode::Off
        } else {
            JitMode::from_env()
        }
    }

    fn safepoint(&mut self, th: &mut VmThread) -> Result<(), Value> {
        self.th = th;
        let r = self.poll_limits();
        self.lr(r)
    }

    fn concat(&mut self, th: &mut VmThread, first: usize, n: usize) -> Result<Value, Value> {
        self.th = th;
        if n == 2 {
            if let (Value::Str(a), Value::Str(b)) = (th.slot(first), th.slot(first + 1)) {
                if a.len() + b.len() >= SMALL {
                    let fits = self.check_text(a.len() + b.len());
                    self.lr(fits)?;
                }
                let s = ByteStr::join(a, b);
                self.gc_debt(s.len());
                return Ok(Value::Str(s));
            }
        }
        if (first..first + n).all(|i| matches!(th.slot(i), Value::Str(_) | Value::Num(_))) {
            let len = ops::plain_len((first..first + n).map(|i| th.slot(i)));
            if len >= SMALL {
                let room = self.room_for_text(len);
                self.lr(room)?;
            }
            let s = ops::concat_plain(&mut self.joined, len, (first..first + n).map(|i| th.slot(i)), crate::number::style(self.lua));
            self.gc_debt(s.len());
            return Ok(Value::Str(s));
        }
        let vals: Vec<Value> = (first..first + n).map(|i| th.slot(i).clone()).collect();
        self.concat_values(th, &vals)
    }

    // ---- tables ---------------------------------------------------------------------------------

    #[inline(always)]
    fn index_quick(&self, obj: &Value, key: &Value) -> Option<Value> {
        match (key, seen_table(obj)?) {
            (Value::Num(n), t) => t.array_hit(*n),
            (Value::Str(k), t) => t.name_hit(k).cloned(),
            _ => None,
        }
    }

    #[inline(always)]
    fn set_index_quick(&self, obj: &Value, key: &Value, val: &Value) -> bool {
        // SAFETY: the table is only written.
        match (key, unsafe { free_table(obj) }) {
            (Value::Num(n), Some(t)) => t.meta.is_none() && t.set_array_hit(*n, val),
            (Value::Str(k), Some(t)) => t.set_name_hit(k, val),
            _ => false,
        }
    }

    #[inline(always)]
    fn field_quick(obj: &Value, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Str(k) = name else { return None };
        seen_table(obj)?.hit(k, hint(ic)).cloned()
    }

    #[inline(always)]
    fn set_field_quick(obj: &Value, name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        // SAFETY: as in `set_index_quick`.
        let (Value::Str(k), Some(t)) = (name, unsafe { free_table(obj) }) else { return false };
        t.set_hit(k, val, hint(ic))
    }

    #[inline(always)]
    fn global_quick(cl: &Closure<Self>, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Str(k) = name else { return None };
        seen(env_of(cl)?)?.hit(k, hint(ic)).cloned()
    }

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        let Value::Table(g) = obj else { return None };
        match key {
            Value::Str(k) => field_read(g, k, &Cell::new(Ic::EMPTY)),
            _ => {
                let t = seen(g)?;
                let v = t.get(key);
                (!v.is_nil() || t.meta.is_none()).then_some(v)
            }
        }
    }

    fn get_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value) -> Result<Value, Value> {
        self.operator(th, |rt| ops::index(rt, &obj, &key))
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        if let Value::Table(g) = obj {
            let mut t = table_mut(g);
            if t.readonly || t.meta.is_some() {
                return false;
            }
            return match key {
                Value::Str(k) => t.set_name(k, val.clone()),
                _ => t.set(key.clone(), val.clone()),
            }
            .is_ok();
        }
        false
    }

    fn set_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value, val: Value) -> Result<(), Value> {
        self.operator(th, |rt| ops::set_index(rt, &obj, &key, val))
    }

    #[inline]
    fn get_field_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let (Value::Table(g), Value::Str(k)) = (obj, name) else { return None };
        field_read(g, k, ic)
    }

    fn get_field_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        self.operator(th, |rt| ops::index(rt, &obj, name))
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        let (Value::Table(g), Value::Str(k)) = (obj, name) else { return false };
        put_field(g, k, val, ic)
    }

    fn set_field_slow(
        &mut self,
        th: &mut VmThread,
        obj: Value,
        name: &Value,
        val: Value,
        _: &Cell<Ic>,
    ) -> Result<(), Value> {
        self.operator(th, |rt| ops::set_index(rt, &obj, name, val))
    }

    #[inline]
    unsafe fn method_into(&mut self, obj: *const Value, name: &Value, ic: &Cell<Ic>, to: *mut Value) -> bool {
        let (Value::Table(g), Value::Str(k)) = (&*obj, name) else {
            let Some(method) = self.get_method_fast(&*obj, name, ic) else { return false };
            let first = (*obj).clone();
            (*to.add(1)).put(first);
            (*to).put(method);
            return true;
        };
        let Field::Has(method) = field(g, k, ic) else { return false };
        let method = method.clone();
        let first = (*obj).clone();
        (*to.add(1)).put(first);
        (*to).put(method);
        true
    }

    #[inline]
    fn get_method_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Str(k) = name else { return None };
        let v = match obj {
            Value::Table(g) => return field_read(g, k, ic).filter(|v| !v.is_nil()),
            Value::Str(_) => {
                let mt = table(self.type_meta[4].as_ref()?);
                let Some(Value::Table(lib)) = self.texts.index_of(&mt) else { return None };
                return table(lib).named(k, hint(ic)).cloned();
            }
            Value::Userdata(_) => {
                let mt = own_metatable(obj)?;
                let mt = table(&mt);
                if mt.event(Tm::Namecall).is_some() {
                    return None;
                }
                let methods = match mt.get_tm(Tm::Index) {
                    Value::Table(g) => g,
                    Value::Function(f) => match crate::bind::class_members(&f) {
                        Some([Value::Table(g), ..]) => g.clone(),
                        _ => return None,
                    },
                    _ => return None,
                };
                let v = table(&methods).get_str_hint(k, hint(ic));
                v
            }
            _ => return None,
        };
        (!v.is_nil()).then_some(v)
    }

    fn get_method_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        if !matches!(obj, Value::Table(_)) {
            let tm = ops::get_tm(self, &obj, Tm::Namecall);
            if !tm.is_nil() {
                // `__namecall` (non-table receivers): call it with the method name as the
                // namecall atom ([`Runtime::namecall_atom`]).
                return Ok(crate::obj::new_entry("namecall", entry_of!(namecall_bound), vec![tm, name.clone()]));
            }
        }
        self.operator(th, |rt| {
            let method = ops::index(rt, &obj, name)?;
            rt.method_of(&obj, name, method)
        })
    }

    fn get_global_fast(&mut self, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Str(k) = name else { return None };
        field_read(&self.globals, k, ic)
    }

    fn get_global_slow(&mut self, th: &mut VmThread, name: &Value, ic: &Cell<Ic>) -> Result<Value, Value> {
        let g = Value::Table(self.globals.clone());
        self.get_field_slow(th, g, name, ic)
    }

    fn set_global_slow(&mut self, th: &mut VmThread, name: &Value, val: Value, ic: &Cell<Ic>) -> Result<(), Value> {
        let g = Value::Table(self.globals.clone());
        self.set_field_slow(th, g, name, val, ic)
    }

    #[inline(always)]
    fn get_global_fast_in(&mut self, cl: &Closure<Self>, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let (Some(env), Value::Str(k)) = (env_of(cl), name) else {
            return None;
        };
        field_read(env, k, ic)
    }

    fn get_global_slow_in(&mut self, th: &mut VmThread, cl: &Closure<Self>, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        let env = self.env_value(cl);
        self.operator(th, |rt| ops::index(rt, &env, name))
    }

    #[inline(always)]
    fn set_global_fast_in(&mut self, cl: &Closure<Self>, name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        let (Some(env), Value::Str(k)) = (env_of(cl), name) else { return false };
        put_field(env, k, val, ic)
    }

    fn set_global_slow_in(
        &mut self,
        th: &mut VmThread,
        cl: &Closure<Self>,
        name: &Value,
        val: Value,
        _: &Cell<Ic>,
    ) -> Result<(), Value> {
        let env = self.env_value(cl);
        self.operator(th, |rt| ops::set_index(rt, &env, name, val))
    }

    // ---- cells and closures -------------------------------------------------------------------

    fn new_cell(&mut self, v: Value) -> Value {
        Value::Userdata(self.heap.heap.alloc_box(Obj::new(ObjKind::Upval(Upval { value: v }))))
    }

    #[inline(always)]
    fn cell_get(cell: &Value) -> Value {
        if let Value::Userdata(g) = cell {
            // SAFETY: cells are only touched by the loop, never borrowed across a hook.
            if let ObjKind::Upval(u) = unsafe { &payload(g).kind } {
                return u.value.clone();
            }
        }
        Value::Nil
    }

    #[inline(always)]
    fn cell_quick(cell: &Value) -> Option<Value> {
        Some(Self::cell_get(cell))
    }

    #[inline(always)]
    fn cell_set(cell: &Value, v: Value) {
        if let Value::Userdata(g) = cell {
            // SAFETY: as `cell_get`.
            if let ObjKind::Upval(u) = unsafe { &mut (*(**g).as_ptr()).kind } {
                u.value.put(v);
            }
        }
    }

    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        let env = Some(self.globals.clone());
        self.made_function(Value::Function(alloc(ObjKind::Closure(LuauFn::new(c, env)))))
    }

    fn new_closure_in(&mut self, parent: &Closure<Self>, c: Closure<Self>) -> Value {
        let env = env_of(parent).cloned().or_else(|| Some(self.globals.clone()));
        self.made_function(Value::Function(alloc(ObjKind::Closure(LuauFn::new(c, env)))))
    }

    #[inline(always)]
    fn new_closure_with(
        &mut self, parent: &Closure<Self>, proto: &Rc<Proto<Self>>, captured: impl ExactSizeIterator<Item: Captured<Self>> + Clone,
    ) -> Value {
        let shared = &proto.data.shared;
        let env = |rt: &Runtime| Some(env_of(parent).unwrap_or(&rt.globals).clone());
        if shared.when() == Sharing::Never {
            let f = new_closure(&self.heap.heap, proto, captured, env(self));
            return self.made_function(f);
        }
        let keep = match shared.get(parent, captured.clone()) {
            Ok(f) => return f,
            Err(keep) => keep,
        };
        let plain = captured.len() == 0 || shared.when() == Sharing::Values;
        let f = new_closure(&self.heap.heap, proto, captured, env(self));
        let f = self.made_function(f);
        if keep {
            shared.keep(&f);
            if plain {
                self.stay(&f);
            }
        }
        f
    }

    // ---- calls ----------------------------------------------------------------------------------

    const DIRECT_LEAVES: bool = true;

    #[inline]
    fn direct_leaf(
        &mut self, closure: &bc::Closure<Self>, _: &Value, args: &[Value], budget: bc::CallBudget,
    ) -> Option<(Value, u32)> {
        let p = &closure.proto;
        if self.debug.attached() || p.data.builtin {
            return None;
        }
        bc::NumericLeaf::direct_in(p, p.nparams as usize, args, budget, |load| {
            let Some(u) = closure.upvals.get(load.b()) else { return false };
            let value = match load.op() {
                Some(bc::Op::GetUpval) => u.clone(),
                Some(bc::Op::GetUpvalCell) => Self::cell_get(u),
                _ => return false,
            };
            matches!(Self::callee(&value), Callee::Closure(c) if std::ptr::eq(c, closure))
        })
    }

    #[inline(always)]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Function(g) = v {
            // SAFETY: a function object never changes kind; `v` keeps it alive.
            match unsafe { &payload(g).kind } {
                ObjKind::Closure(f) => Callee::Closure(&f.cl),
                _ => Callee::Native,
            }
        } else {
            Callee::Other
        }
    }

    fn call_native(&mut self, th: &mut VmThread, call: NativeCall) -> Result<NativeRet, Value> {
        self.th = th;
        let Value::Function(g) = th.slot(call.func) else {
            unreachable!("call_native on a non-function")
        };
        let g = g.clone();
        // SAFETY: a native function object is never mutably borrowed across a call.
        let (nf, name, steps) = match unsafe { &payload(&g).kind } {
            ObjKind::Native(n) => (n.f, n.name, n.steps),
            _ => unreachable!("call_native on a Luau function"),
        };
        let mut args = self.bufs.pop().unwrap_or_default();
        th.take_slots(call.first(), call.nargs, &mut args);
        let mut out = self.bufs.pop().unwrap_or_default();
        let prev = self.callee.replace(g);
        let within = self.in_native(steps);
        let r = nf(self, &args, &mut out);
        self.within = within;
        let native = std::mem::replace(&mut self.callee, prev);
        args.clear();
        self.bufs.push(args);
        let res = match r {
            Ok(()) => {
                if std::mem::take(&mut self.yield_req) {
                    if !self.may_yield(th) {
                        self.yield_cont = None;
                        out.clear();
                        self.bufs.push(out);
                        return Err(self.vm_error(VmError::YieldOutside));
                    }
                    std::mem::swap(&mut self.yielded, &mut out);
                    out.clear();
                    Ok(NativeRet::Yield(0))
                } else {
                    let n = out.len();
                    th.push_all(&mut out);
                    Ok(NativeRet::Return(n))
                }
            }
            Err(e) => {
                out.clear();
                Err(self.native_ended(th, native, name, e))
            }
        };
        self.bufs.push(out);
        res
    }

    fn finish_native(&mut self, th: &mut VmThread, func: usize, given: Vec<Value>) -> Result<usize, Value> {
        self.th = th;
        let state = th.slot(func).clone();
        let (native, r) = self.go_on(&state, given);
        match r {
            Ok(mut values) => {
                let n = values.len();
                th.push_all(&mut values);
                Ok(n)
            }
            Err(e) => {
                let name = match native.as_ref().map(|g| g.borrow()).as_deref() {
                    Some(Obj { kind: ObjKind::Native(n), .. }) => n.name,
                    _ => "",
                };
                Err(self.native_ended(th, native, name, e))
            }
        }
    }

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(&mut self, _: (&Proto<Self>, usize), callee: &Value, _: Option<&Value>, args: &[Value]) -> Option<Result<Value, Value>> {
        self.run_leaf(callee, args, crate::bind::first_of)
    }

    const LEAF_RESULTS: bool = true;

    #[inline]
    fn native_leaf_all(&mut self, callee: &Value, args: &[Value], out: &mut Vec<Value>, many: &mut bool) -> Option<Result<Value, Value>> {
        self.run_leaf(callee, args, |rt, mark, args, r| {
            *many = true;
            crate::bind::all_of(rt, mark, args, r, out)
        })
    }

    const RAW_ENTRIES: bool = true;

    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Value) -> Option<lumen_bind::RawEntry> {
        native_func(f)?.raw.copied()
    }

    #[cfg(feature = "jit")]
    fn raw_error(&mut self, th: &mut VmThread, call: NativeCall, error: lumen_bind::NativeError) -> Value {
        self.th = th;
        let name = native_func(th.slot(call.func)).map_or("", |n| n.name);
        let e = crate::bind::native_error(self, error);
        self.native_failed(name, e)
    }

    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, th: &mut VmThread, call: NativeCall, n: i128) -> Result<Value, Value> {
        self.th = th;
        let name = native_func(th.slot(call.func)).map_or("", |n| n.name);
        <crate::bind::Luau as lumen_bind::Host>::from_int(self, n).map_err(|e| self.native_failed(name, e))
    }

    fn call_other(&mut self, th: &mut VmThread, call: NativeCall) -> Result<CallOther, Value> {
        self.th = th;
        let f = th.slot(call.func).clone();
        let tm = ops::get_tm(self, &f, Tm::Call);
        if !matches!(tm, Value::Function(_)) {
            return Err(self.vm_error(VmError::NotCallable(&f)));
        }
        let first = call.first();
        for i in (0..call.nargs).rev() {
            let v = th.slot(first + i).clone();
            th.set_slot(first + i + 1, v);
        }
        th.set_slot(first, f);
        th.set_callee(&call, tm);
        Ok(CallOther::Retry { nargs: call.nargs + 1 })
    }

    // ---- generic for --------------------------------------------------------------------------

    fn iter_prep(&mut self, th: &mut VmThread, a: usize) -> Result<(), Value> {
        let f = th.slot(a).clone();
        if matches!(f, Value::Function(_)) {
            return Ok(());
        }
        self.th = th;
        let mt = match &f {
            Value::Table(_) | Value::Userdata(_) => own_metatable(&f),
            Value::Object(_) => crate::class::metatable_of(&f),
            _ => None,
        };
        if let Some(mt) = &mt {
            let it = table(mt).get_tm(Tm::Iter);
            if !it.is_nil() {
                let given = self.operator(th, |rt| rt.call(&it, std::slice::from_ref(&f)))?;
                return self.iterate_with(th, a, given.into_iter());
            }
            if !table(mt).get_tm(Tm::Call).is_nil() {
                return Ok(());
            }
        }
        if let Value::Table(_) = f {
            th.set_slot(a + 1, f);
            th.set_slot(a + 2, Value::Nil);
            th.set_slot(a, Value::Nil);
            return Ok(());
        }
        let e = self.iter_error(&f);
        Err(self.raise(e))
    }

    #[inline]
    fn iter_next(&mut self, th: &mut VmThread, a: usize, nv: usize) -> Result<IterStep, Value> {
        let g = th.slot(a);
        let builtin = g.is_nil() || Runtime::is_native(g, &self.next_fn);
        if builtin {
            let Value::Table(t) = th.slot(a + 1) else {
                return Ok(IterStep::Call);
            };
            let r = table(t).next(th.slot(a + 2));
            return match r {
                Ok(Some((k, v))) => {
                    put_vars(th, a, nv, [k, v]);
                    Ok(IterStep::Values)
                }
                Ok(None) => Ok(IterStep::Done),
                Err(()) => {
                    let e = LuauError::core("invalid key to 'next'");
                    Err(self.raise(e))
                }
            };
        }
        if Runtime::is_native(g, &self.inext_fn) {
            let (Value::Table(t), Value::Num(i)) = (th.slot(a + 1), th.slot(a + 2)) else {
                return Ok(IterStep::Call);
            };
            let i = *i as i64 + 1;
            let v = table(t).get_int(i);
            if v.is_nil() {
                return Ok(IterStep::Done);
            }
            put_vars(th, a, nv, [Value::Num(i as f64), v]);
            return Ok(IterStep::Values);
        }
        Ok(IterStep::Call)
    }

    #[inline(always)]
    unsafe fn iter_quick(&mut self, r: *mut Value, nvars: usize) -> Option<bool> {
        let (g, of, at) = (&*r, seen_table(&*r.add(1))?, &*r.add(2));
        let (k, v) = if g.is_nil() || Runtime::is_native(g, &self.next_fn) {
            match of.after(at)? {
                Some(entry) => entry,
                None => return Some(false),
            }
        } else if Runtime::is_native(g, &self.inext_fn) {
            let Value::Num(i) = at else { return None };
            let i = lumen_common::float::exact_u32(*i)? as f64 + 1.0;
            match of.array_hit(i) {
                Some(v) => (Value::Num(i), v),
                None if of.hash_len() == 0 => return Some(false),
                None => return None,
            }
        } else {
            return None;
        };
        (*r.add(3)).put(k);
        if nvars >= 2 {
            (*r.add(4)).put(v);
            for i in 2..nvars {
                (*r.add(3 + i)).put(Value::Nil);
            }
        }
        Some(true)
    }

    // ---- extension ops --------------------------------------------------------------------------

    fn ext_len(op: u8, _: u32) -> usize {
        extops::ext_len(op)
    }

    const EXT_LEAF: bool = true;

    #[inline(always)]
    unsafe fn ext_leaf(&mut self, cl: &Closure<Self>, _: usize, i: &bc::Insn, regs: *mut Value) -> bool {
        if i.opcode() != extops::GET_IMPORT {
            return self.leaf_op(&cl.proto.consts, i, regs);
        }
        let cached = &cl.proto.consts[i.aux as usize];
        if cached.is_nil() || !seen(env_of(cl).unwrap_or(&self.globals)).is_some_and(|env| env.safeenv) {
            return false;
        }
        (*regs.add(i.a())).put(cached.clone());
        true
    }

    #[cfg(feature = "jit")]
    const JIT_FAST_HOOKS: bool = true;
    #[cfg(feature = "jit")]
    const JIT_CLOSURE_LEAF: bool = true;

    #[cfg(feature = "jit")]
    fn jit_ext_reads(_: &Proto<Self>, i: &bc::Insn) -> Option<[(u8, u8); 2]> {
        let (a, b, c) = (i.a() as u8, i.b() as u8, i.c() as u8);
        match i.opcode() {
            extops::NEW_TABLE | extops::GET_IMPORT => Some([(0, 0); 2]),
            extops::NEW_FIELDS => Some([(b, 2 * c), (0, 0)]),
            extops::SET_LIST if c != 0 => Some([(a, 1), (b, c - 1)]),
            extops::TO_STRING => Some([(b, 1), (0, 0)]),
            _ => None,
        }
    }

    const DEBUG_TRAP: Option<u32> = Some(bc::insn::abc(extops::TRAP, 0, 0, 0));

    fn twin_data(p: &Proto<Self>, _: &[usize]) -> ProtoInfo {
        p.data.clone()
    }

    #[inline(always)]
    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        crate::debugger::repr(v)
    }

    fn debug_children(&mut self, v: &Value) -> Vec<(String, Value)> {
        crate::debugger::children(v)
    }

    #[inline(never)]
    fn ext(&mut self, th: &mut VmThread, cx: ExtCtx<'_, Self>) -> Result<ExtFlow<Value>, Value> {
        let i = cx.insn;
        let r = |x: usize| cx.base + x;
        match i.opcode() {
            extops::TRAP => return lumen_vm::bytecode::debug::trap_op(self, th, &cx),
            extops::NEW_TABLE => {
                let (na, nh) = ((i.aux >> 16) as usize, (i.aux & 0xffff) as usize);
                let table = self.script_table(na, nh, &Value::Nil);
                th.set_slot(r(i.a()), self.lr(table)?);
                self.gc_check();
            }
            extops::NEW_FIELDS => {
                let pairs: Vec<Value> = (0..2 * i.c()).map(|j| th.slot(r(i.b()) + j).clone()).collect();
                let table = self.fields_table(&cx.closure.proto.consts[i.aux as usize], &pairs);
                th.set_slot(r(i.a()), self.lr(table)?);
                self.gc_check();
            }
            extops::SET_LIST => {
                let Value::Table(t) = th.slot(r(i.a())).clone() else {
                    unreachable!("SET_LIST on a non-table")
                };
                let n = if i.c() == 0 { th.top() - r(i.b()) } else { i.c() - 1 };
                if n > 0 {
                    let vals = (0..n).map(|j| th.slot(r(i.b()) + j).clone());
                    let result = table_mut(&t).set_list(i.aux as usize, vals);
                    self.lr(result.map_err(crate::table::KeyError::error))?;
                }
            }
            extops::TO_STRING => {
                let v = th.slot(r(i.b())).clone();
                let s = match v {
                    Value::Str(s) => s,
                    v => self.operator(th, |rt| ops::tostring(rt, &v))?,
                };
                th.set_slot(r(i.a()), Value::Str(s));
            }
            extops::COVERAGE => {
                *self.coverage.entry((cx.proto as *const Proto<Runtime> as usize, cx.pc as u32)).or_insert(0) += 1;
            }
            extops::GET_IMPORT => {
                let k = i.aux as usize;
                let env = env_of(cx.closure).cloned().unwrap_or_else(|| self.globals.clone());
                let cached = &cx.proto.consts[k];
                if !cached.is_nil() && table(&env).safeenv {
                    th.set_slot(r(i.a()), cached.clone());
                } else {
                    let v = self.import(th, Value::Table(env), &cx.proto.consts[k + 1..=k + i.c()])?;
                    th.set_slot(r(i.a()), v);
                }
            }
            extops::GET_ENV => {
                let env = env_of(cx.closure).unwrap_or(&self.globals).clone();
                self.unsafe_env(&env);
                th.set_slot(r(i.a()), Value::Table(env));
            }
            extops::GET_UDATA_FIELD => {
                self.th = th;
                let obj = th.slot(r(i.b())).clone();
                let key = cx.proto.consts[i.aux as usize].clone();
                #[cfg(feature = "jit")]
                let hooked = match (self.userdata_access, &key) {
                    (Some(hook), Value::Str(k)) if th.native_caller() => {
                        let ty = self.compile_opts.userdata_types.get(i.c()).cloned().unwrap_or_default();
                        hook(self, &ty, &obj, k.as_bytes())
                    }
                    _ => None,
                };
                #[cfg(not(feature = "jit"))]
                let hooked: Option<LResult<Value>> = None;
                let v = match hooked {
                    Some(v) => self.lr(v)?,
                    None => self.operator(th, |rt| ops::index(rt, &obj, &key))?,
                };
                th.set_slot(r(i.a()), v);
            }
            extops::NEW_CLASS | extops::CLASS_METHOD | extops::GET_PRIVATE | extops::SET_PRIVATE | extops::DEFINE => {
                self.th = th;
                return crate::class::ext(self, th, &cx).map_err(|e| self.raise(e));
            }
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }

    // ---- errors ---------------------------------------------------------------------------------

    fn for_coerce(&mut self, v: &Value) -> Option<f64> {
        ops::to_number_in(v, self.lua)
    }

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        self.err_kind = ErrKind::Runtime;
        self.trace.clear();
        Value::str(match e {
            VmError::StackOverflow => "stack overflow".to_string(),
            VmError::NotCallable(v) => format!("attempt to call a {} value", ops::type_name(self, v)),
            VmError::ForLoop(p, v) => format!(
                "invalid 'for' {} (number expected, got {})",
                match p {
                    ForPart::Initial => "initial value",
                    ForPart::Limit => "limit",
                    ForPart::Step => "step",
                },
                ops::type_name(self, v)
            ),
            VmError::YieldOutside => {
                if self.thread().yieldable() {
                    self.err_kind = ErrKind::Thrown;
                    "attempt to yield across metamethod/C-call boundary".to_string()
                } else {
                    "attempt to yield from outside a coroutine".to_string()
                }
            }
            VmError::BadOp(op) => format!("invalid opcode {op}"),
            VmError::OutOfTicks(message) => message.to_string(),
        })
    }

    fn throw_at(&mut self, exc: &mut Value, at: Site<'_, Self>) {
        let line = at.line();
        if at.raised {
            let fresh = self.err_kind != ErrKind::Passing;
            if fresh && !std::mem::take(&mut self.trace_native) {
                self.trace.clear();
            }
            if self.err_kind == ErrKind::Runtime && !at.proto.data.builtin {
                if let Value::Str(s) = exc {
                    let pre = format!("{}:{line}: ", at.proto.data.src);
                    *exc = Value::Str(ByteStr::concat2(pre.as_bytes(), s.as_bytes()));
                }
            }
            self.err_kind = ErrKind::Passing;
            if self.trace.len() < 64 {
                self.trace.push(trace_line(at.proto, line));
            }
            if fresh {
                let cso = std::mem::take(&mut self.cstack_overflow);
                xpcall_handler(self, exc, cso);
            }
            if fresh && self.thread().catcher().is_none() && !self.co_stack.is_empty() {
                self.dead_frames = frames_of(self.thread()).iter().take(200).map(|f| (f.func.clone(), f.line())).collect();
            }
        } else if self.trace.len() < 64 {
            self.trace.push(trace_line(at.proto, line));
        }
    }
}


/// Resume coroutine `g` raising `err` at its suspension point (`lua_resumeerror`).
pub fn resume_error(rt: &mut Runtime, g: &Gc<Obj>, err: Value) -> Result<Vec<Value>, Value> {
    rt.pending_resume_error = Some(err);
    resume(rt, g, &[])
}

/// When the error `exc`, just raised, will be caught by an `xpcall`, run its handler now (as
/// upstream does before the stack unwinds) and replace `exc` with the handler's first result,
/// or with "error in error handling" when the handler fails. The handler runs as a nested call,
/// so it cannot yield, and errors inside it do not run it again.
///
/// Upstream runs the handler before the calls being unwound give back their count of calls
/// from Rust; after a "C stack overflow" (`cso`) that count includes the call that failed.
fn xpcall_handler(rt: &mut Runtime, exc: &mut Value, cso: bool) {
    let th = rt.thread();
    let Some((fi, 0)) = th.catcher() else { return };
    let Some(f) = th.frames().nth(fi) else { return };
    let Some(lib) = rt.lib.as_ref() else { return };
    if !std::ptr::eq(f.proto, Rc::as_ptr(&lib.xpcall)) || rt.xp_active.contains(&f.base) {
        return;
    }
    let base = f.base;
    let handler = th.slot(base + 1).clone();
    let trace = rt.trace.len();
    let th = rt.th;
    // Room past the call limit, so a handler runs after a stack overflow (as upstream).
    // SAFETY: `th` is the live current thread.
    unsafe { (*th).set_max_depth(MAX_CALLS + 200 * (rt.xp_active.len() as u32 + 1)) };
    rt.cnest += cso as u32;
    rt.xp_active.push(base);
    let mut out = Vec::new();
    let r = call_hook(rt, &handler, std::slice::from_ref(exc), &mut out);
    rt.xp_active.pop();
    rt.cnest -= cso as u32;
    unsafe { (*th).set_max_depth(MAX_CALLS + 200 * rt.xp_active.len() as u32) };
    rt.trace.truncate(trace);
    rt.err_kind = ErrKind::Passing;
    *exc = match r {
        Ok(()) => out.into_iter().next().unwrap_or_default(),
        // Out of memory again keeps its status (and message), as upstream.
        Err(e) if is_oom(exc) && is_oom(&e.value) => e.value,
        Err(_) => Value::str("error in error handling"),
    };
}

/// The error `e` of a library function that runs from a built-in frame (`luaL_error`): the
/// position is that of the Luau function calling it.
pub(crate) fn library_error(rt: &Runtime, e: LuauError) -> LuauError {
    if e.kind != ErrKind::Runtime {
        return e;
    }
    match e.value {
        Value::Str(s) => LuauError::thrown(Value::Str(ByteStr::concat2(rt.where_(2).as_bytes(), s.as_bytes()))),
        value => LuauError::thrown(value),
    }
}

#[lumen_bind::op(name = "pcall")]
fn pcall_missing(rt: &mut crate::runtime::LuauCtx) -> LResult<()> {
    Err(library_error(rt, LuauError::rt("missing argument #1")))
}

/// `xpcall`'s check of its handler argument (a nil handler counts as missing).
#[lumen_bind::op(name = "xpcall")]
fn xpcall_check(rt: &mut crate::runtime::LuauCtx, h: Value) -> LResult<()> {
    let e = match h {
        Value::Function(_) => return Ok(()),
        Value::Nil => LuauError::rt("missing argument #2 to 'xpcall' (function expected)"),
        o => LuauError::rt(format!(
            "invalid argument #2 to 'xpcall' (function expected, got {})",
            o.type_name()
        )),
    };
    Err(library_error(rt, e))
}

fn is_oom(v: &Value) -> bool {
    matches!(v, Value::Str(s) if s.as_bytes() == b"not enough memory")
}

/// The method `get_method_slow` returns for a `__namecall` receiver: upvalues `[tm, name]`.
pub(crate) fn namecall_bound(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let ups = rt.callee_upvals();
    let (Some(tm), Some(Value::Str(name))) = (ups.first(), ups.get(1)) else { return Ok(()) };
    let prev = rt.namecall.replace(name.clone());
    let r = rt.call_into(tm, args, out);
    rt.namecall = prev;
    r
}

impl Runtime {
    /// The method name of the `__namecall` call running (`lua_namecallatom`).
    pub fn namecall_atom(&self) -> Option<&ByteStr> {
        self.namecall.as_ref()
    }

    /// Whether the Luau function calling the running native is running native code
    /// (`luaG_isnative(L, 1)`).
    #[cfg(feature = "jit")]
    pub fn caller_is_native(&self) -> bool {
        self.thread().native_caller()
    }

    /// Whether functions can run as native code: the shared JIT has a backend and is not off
    /// (`luau_codegen_supported()` with code generation enabled).
    #[cfg(feature = "jit")]
    pub fn codegen_supported(&self) -> bool {
        bc::jit::supported(self)
    }
}

/// Upvalue `i` (0-based) of function `f`, read through its cell (`lua_getupvalue`); `None` for
/// natives and out-of-range indices.
pub fn upvalue(f: &Value, i: usize) -> Option<Value> {
    let Value::Function(g) = f else { return None };
    let v = match &g.borrow().kind {
        ObjKind::Closure(c) => c.cl.upvals.get(i)?.clone(),
        ObjKind::Native(n) => n.upvals.get(i)?.clone(),
        _ => return None,
    };
    Some(match &v {
        Value::Userdata(u) => match &u.borrow().kind {
            ObjKind::Upval(c) => c.value.clone(),
            _ => v.clone(),
        },
        _ => v,
    })
}
