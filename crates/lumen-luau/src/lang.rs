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

#[cfg(feature = "aot-control")]
mod control;
#[cfg(feature = "aot-dynamic")]
mod dynamic;
#[cfg(feature = "aot-dynamic")]
pub use dynamic::compile_dynamic;

use std::cell::Cell;
use std::rc::Rc;

use lumen_vm::bytecode::{
    self as bc, ArithOp, Builder, CallOther, Callee, Closure, CmpOp, ExtCtx, ExtFlow, Exit, ForPart,
    IterStep, Lang, NativeCall, NativeRet, Op, Proto, Site, VmError,
};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{
    vec_layout, ArraySpec, VecSpec, CallSpec, CellSpec, ExtJit, FieldSpec, JitMode, JitSpec, LenSpec, PackFns, RcSpec, TableSpec, Truth, Width, Zero,
};
use lumen_vm::exec::{IcSlot, Suspend};
use lumen_vm::heap::Gc;
#[cfg(feature = "jit")]
use lumen_vm::heap::GcBox;
use lumen_vm::string::ByteStr;

use crate::compile::{compile_with, CompileTarget, FuncInfo};
use crate::error::{ErrKind, LResult, LuauError};
use crate::extops;
use crate::obj::{alloc, own_metatable, table, table_mut, CoStatus, LuauFn, Obj, ObjKind, Upval};
use crate::ops;
use crate::runtime::{Runtime, VmThread, MAX_CALLS, MAX_NATIVE_DEPTH};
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

/// Preserve parameter guards and `@native` requests as bytecode metadata in every build.
fn apply_hints(p: &Proto<Runtime>, all: bool) -> bool {
    if !p.data.param_masks.is_empty() {
        p.set_param_guards(p.data.param_masks.clone());
    }
    if all || p.data.native {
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
}

#[inline(always)]
fn hint(ic: &Cell<Ic>) -> &Cell<u32> {
    // SAFETY: `Ic` is a transparent `u32`.
    unsafe { &*(ic as *const Cell<Ic> as *const Cell<u32>) }
}

/// Copy a raw table value. A miss with a metatable must retry through
/// ordinary indexing, which may call user code.
#[inline(always)]
fn table_read(g: &Gc<Obj>, key: &Value, ic: Option<&Cell<Ic>>) -> Option<Value> {
    // SAFETY: the VM checks for a mutable borrow. Raw equality, hashing,
    // cache updates and value copies neither mutate the table nor re-enter.
    let obj = unsafe { g.try_borrow_unguarded() }.ok()?;
    let ObjKind::Table(t) = &obj.kind else { return None };
    let v = match ic {
        Some(ic) => {
            let Value::Str(k) = key else { return None };
            t.get_str_hint(k, hint(ic))
        }
        None => t.get(key),
    };
    (!v.is_nil() || t.meta.is_none()).then_some(v)
}

/// The payload of `g`, without a borrow guard.
///
/// # Safety
/// No mutable borrow of the object is live while the reference is used.
#[inline(always)]
unsafe fn payload(g: &Gc<Obj>) -> &Obj {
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
            let len = b.iter().position(|&c| c == b'\n' || c == b'\r').unwrap_or(b.len());
            let max = BUF - "[string \"...\"]".len() - 1;
            let len = len.min(max);
            if len < b.len() {
                format!("[string \"{}...\"]", lossy(&b[..len]))
            } else {
                format!("[string \"{name}\"]")
            }
        }
    }
}

thread_local! {
    /// The string constants of the chunk being loaded, by content: one object per distinct
    /// string, so field inline caches (which compare key identity) hit across its functions.
    static CHUNK_STRS: std::cell::RefCell<Option<std::collections::HashMap<Vec<u8>, ByteStr>>> =
        const { std::cell::RefCell::new(None) };
}

/// Interns the string constants of every compile while alive (see `CHUNK_STRS`).
struct InternScope;

impl InternScope {
    fn new() -> InternScope {
        CHUNK_STRS.with(|m| *m.borrow_mut() = Some(Default::default()));
        InternScope
    }
}

impl Drop for InternScope {
    fn drop(&mut self) {
        CHUNK_STRS.with(|m| *m.borrow_mut() = None);
    }
}

impl CompileTarget for Runtime {
    fn str_const(s: &[u8]) -> Value {
        CHUNK_STRS.with(|m| match &mut *m.borrow_mut() {
            Some(map) => Value::Str(map.entry(s.to_vec()).or_insert_with(|| ByteStr::from_bytes(s)).clone()),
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
    }
}

pub(crate) fn finish(b: Builder<Runtime>) -> Rc<Proto<Runtime>> {
    Rc::new(b.finish(builtin_data()).expect("built-in bytecode verifies"))
}

impl LibProtos {
    pub fn new() -> LibProtos {
        // pcall(f, ...): R0 = f.
        let mut b = Builder::<Runtime>::new("pcall", 1, true);
        let h = b.jump(Op::PushHandler, 1);
        b.abc(Op::Move, 1, 0, 0);
        b.abc(Op::Varargs, 2, 0, 0);
        b.abc(Op::Call, 1, 0, 0);
        b.abc(Op::PopHandler, 0, 0, 0);
        b.abc(Op::LoadBool, 0, 1, 0);
        b.abc(Op::Return, 0, 0, 0);
        b.here(h).expect("short branch");
        b.abc(Op::LoadBool, 0, 0, 0);
        b.abc(Op::Return, 0, 3, 0);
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
        let co_resume = finishing_proto("resume", true, native_entry::<co::resume_start::Op>("resume"));
        let co_close = finishing_proto("close", false, native_entry::<co::close_start::Op>("close"));
        LibProtos { pcall, xpcall, tramp, co_resume, co_close }
    }
}

fn native_entry<N: lumen_bind::Native<crate::bind::Luau>>(name: &'static str) -> Value {
    crate::obj::new_native(name, <crate::bind::Luau as lumen_bind::Host>::entry::<N>(), Vec::new())
}

/// `coroutine.resume(co, ...)` / `coroutine.close(co)`: `start(co, ...)`, then each finalizer
/// the coroutine left (protected; an error ends the chain), then the stored result.
pub fn finishing_proto(name: &str, vararg: bool, start: Value) -> Rc<Proto<Runtime>> {
    use crate::stdlib::coroutine as co;
    let mut b = Builder::<Runtime>::new(name, 1, vararg);
    let k_start = b.konst(start);
    let k_next = b.konst(native_entry::<co::finish_next::Op>("finalize"));
    let k_err = b.konst(native_entry::<co::finish_error::Op>("finalize"));
    let k_res = b.konst(native_entry::<co::finish_result::Op>("finalize"));
    b.load_k(1, k_start);
    b.abc(Op::Move, 2, 0, 0);
    if vararg {
        b.abc(Op::Varargs, 3, 0, 0);
        b.abc(Op::Call, 1, 0, 1);
    } else {
        b.abc(Op::Call, 1, 2, 1);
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

impl Default for LibProtos {
    fn default() -> Self {
        LibProtos::new()
    }
}

/// A function object running `proto` with `upvals` in environment `env`.
pub fn new_function(proto: Rc<Proto<Runtime>>, upvals: Vec<Value>, env: Option<Gc<Obj>>) -> Value {
    Value::Function(alloc(ObjKind::Closure(LuauFn {
        cl: Closure {
            proto,
            upvals: upvals.into_boxed_slice(),
        },
        env,
    })))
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
        let p = self.compile_proto(src, chunk)?;
        Ok(self.load_proto(
            p,
            #[cfg(feature = "jit")]
            None,
        ))
    }

    /// Compile `src` to its main prototype without loading it.
    pub fn compile_proto(&mut self, src: &[u8], chunk: &str) -> LResult<Rc<Proto<Runtime>>> {
        #[cfg(feature = "llvm")]
        let llvm = bc::jit::llvm::enabled();
        #[cfg(not(feature = "llvm"))]
        let llvm = false;
        let body = crate::parser::parse(src, chunk).map_err(|e| compile_error(chunk, e.line, &e.msg))?;
        self.compile_parsed(&body, chunk, llvm)
    }

    fn compile_parsed(&self, body: &crate::ast::FuncBody, chunk: &str, llvm: bool) -> LResult<Rc<Proto<Runtime>>> {
        let interned = InternScope::new();
        // Keep ordinary Luau compile options unchanged. LLVM can also use
        // annotated parameters outside --!native modules, guarded at entry.
        let mut opts;
        let opts = if llvm && self.compile_opts.type_info_level == 0 {
            opts = self.compile_opts.clone();
            opts.type_info_level = 1;
            &opts
        } else {
            &self.compile_opts
        };
        let p = compile_with::<Runtime>(body, chunk, opts)
            .map_err(|e| compile_error(chunk, e.line, &e.msg))?;
        drop(interned);
        Ok(p)
    }

    /// Compile `src` to a bytecode image (AOT-BC).
    pub fn compile_image(&mut self, src: &[u8], chunk: &str) -> LResult<Vec<u8>> {
        let p = self.compile_proto(src, chunk)?;
        crate::image::encode(&p, chunk).map_err(LuauError::rt)
    }

    /// Apply the same type hints as loading the module, without compiling it
    /// with the host JIT or evaluating its imports.
    #[cfg(feature = "llvm")]
    pub fn compile_llvm(&mut self, src: &[u8], chunk: &str, compiler: &mut bc::jit::llvm::Compiler) -> Result<(), String> {
        let module = crate::parser::parse(src, chunk)
            .map_err(|e| compile_error(chunk, e.line, &e.msg).message())?;
        let root = self.compile_parsed(&module, chunk, true).map_err(|e| e.message())?;
        #[cfg(feature = "aot-suspension")]
        let resumable = compiler.resume_mode().is_some();
        #[cfg(not(feature = "aot-suspension"))]
        let resumable = false;
        if compiler.closed_numeric() || resumable {
            use crate::ast::{ExprKind, Stat, UpvalSource};
            use bc::jit::llvm::{NumericBody, NumericTarget};
            // Resolve captures by the parser's local identity. Two locals
            // with the same spelling are not a proof of the same closure.
            let mut bindings = std::collections::BTreeMap::new();
            for stat in &module.body.stats {
                match stat {
                    // LocalFunction initializes a cell even when there is no
                    // later assignment. Check the actual writes below.
                    Stat::LocalFunction { id, func } => {
                        bindings.insert(*id, (module.locals[*id as usize].name.as_ref(), func));
                    }
                    Stat::Return { exprs, .. } if exprs.len() == 1
                        && matches!(exprs[0].kind, ExprKind::Local(id) if bindings.contains_key(&id)) => {}
                    _ => return Err("Lua numeric exports require immutable local functions".into()),
                }
            }
            if bindings.len() != root.protos.len() ||
                bindings.values().map(|(name, _)| *name).collect::<std::collections::BTreeSet<_>>().len() != bindings.len() {
                return Err("Lua closure set does not match the declared bindings".into());
            }
            let mut graph = Vec::new();
            #[cfg(feature = "aot-suspension")]
            let mut suspended = Vec::new();
            for p in &root.protos {
                let (_, f) = bindings.values().find(|(name, _)| *name == &*p.name)
                    .ok_or("unresolved Lua function binding")?;
                if !p.protos.is_empty() || f.upvals.len() != usize::from(p.nupvals)
                    || p.insns().any(|(_, i)| i.op() == Some(bc::Op::SetUpvalCell))
                {
                    return Err("nested Lua closures require the runtime".into());
                }
                apply_hints(p, self.native_all);
                let params = 0..usize::from(p.nparams);
                let mut body = NumericBody::new(p, params.clone());
                #[cfg(feature = "aot-suspension")]
                let mut plan = bc::jit::llvm::ResumeBody::new(p, params, lumen_vm::aot_abi::COROUTINE);
                for (pc, i) in p.insns() {
                    if matches!(i.op(), Some(bc::Op::GetUpvalCell | bc::Op::GetUpval)) {
                        let Some((_, UpvalSource::Local(id))) = f.upvals.get(i.b()) else {
                            return Err("indirect Lua capture requires the runtime".into());
                        };
                        let (name, _) = bindings.get(id).ok_or("mutable Lua upvalue")?;
                        if resumable {
                            #[cfg(feature = "aot-delegation")]
                            {
                                let target = root.protos.iter().position(|q| &*q.name == *name)
                                    .ok_or("unresolved Lua coroutine binding")?;
                                let (call, next) = plan.scalar_call(pc, i.a())?;
                                plan.delegate(call, target, i.a() + 1, i.a(), next);
                                continue;
                            }
                            #[cfg(not(feature = "aot-delegation"))]
                            return Err("Lua coroutine calls require aot-delegation".into());
                        }
                        body.bind(pc, i.a(), NumericTarget::Function((*name).into()));
                    } else if i.opcode() == extops::GET_IMPORT && i.c() == 2 {
                        #[cfg(feature = "aot-suspension")]
                        if resumable {
                            if import_pair(p, i.aux as usize) != Some(("coroutine", "yield")) {
                                return Err("unproved Lua coroutine import".into());
                            }
                            let (call, next) = plan.scalar_call(pc, i.a())?;
                            plan.ops.insert(call, bc::jit::llvm::ResumeOp::Pause {
                                src: i.a() + 1, dst: i.a(), reason: lumen_vm::aot_abi::YIELDED, next,
                            });
                            continue;
                        }
                        if let Some(("math", name)) = import_pair(p, i.aux as usize) {
                            let target = match name {
                                "abs" => NumericTarget::Absolute,
                                #[cfg(feature = "aot-builtins")]
                                "ceil" | "floor" | "round" | "sqrt" | "atan" | "atan2" | "sin" | "cos"
                                | "tan" | "asin" | "acos" | "sinh" | "cosh" | "tanh" | "exp" | "log10"
                                | "pow" | "fmod" => compiler.math_target(name)?,
                                _ => continue,
                            };
                            body.bind(pc, i.a(), target);
                        }
                    }
                }
                #[cfg(feature = "aot-suspension")]
                if resumable { suspended.push(plan); } else { graph.push(body); }
                #[cfg(not(feature = "aot-suspension"))]
                graph.push(body);
            }
            #[cfg(feature = "aot-suspension")]
            if resumable {
                let root = suspended.iter().position(|p| compiler.wants_function(&p.proto.name))
                    .ok_or("missing Lua coroutine entry")?;
                #[cfg(feature = "aot-delegation")]
                return compiler.add_resume_graph(&suspended, root);
                #[cfg(not(feature = "aot-delegation"))]
                return compiler.add_resumable(suspended.swap_remove(root));
            }
            compiler.add_numeric(self, &graph)?;
            return Ok(());
        }
        for p in bc::jit::aot::tree(&root) {
            apply_hints(&p, self.native_all);
            #[cfg(feature = "aot-lowering")]
            if compiler.managed() {
                use bc::{Op, jit::llvm::ManagedOp as M};
                use lumen_vm::aot_abi::{BYTES, ONE_BASED};
                #[cfg(feature = "aot-control")]
                if compiler.wants_function(&p.name) && !p.protos.is_empty() {
                    if let Some(proof) = control::protected(&module, &p)? {
                        compiler.add_caught_return(self, &p, p.data.clone(), proof)?;
                        continue;
                    }
                    let bodies = Self::lexical_call(&p)?;
                    compiler.add_control(self, &bodies, 0)?;
                    continue;
                }
                // The size in NewTable is just a hint. For a dense literal
                // require the one SetList which proves every position filled.
                let mut pending = None;
                compiler.add_managed(self, &p, 0..usize::from(p.nparams), None, |_, i| {
                    let (a, b, c) = (i.a(), i.b(), i.c());
                    if let Some((table, n)) = pending {
                        if i.opcode() == extops::SET_LIST && table == a && c == n + 1 && i.aux == 1 {
                            pending = None;
                            return Ok(Some(M::Fill { array: a, first: b, count: n, offset: 0 }));
                        }
                        if !matches!(i.op(), Some(Op::Move | Op::LoadInt | Op::LoadK | Op::LoadKX))
                            || a == table || i.op() == Some(Op::Move) && b == table
                        {
                            return Err("unproved Lua list initializer".into());
                        }
                    }
                    if let Some(Value::Str(s)) = M::literal(i).and_then(|k| p.consts.get(k)) {
                        return Ok(Some(M::Text { dst: a, mode: BYTES, bytes: s.as_bytes().to_vec() }));
                    }
                    let name = || match p.consts.get(i.k()) {
                        Some(Value::Str(s)) => Ok(s.as_bytes().to_vec()),
                        _ => Err("expected a literal Lua table key"),
                    };
                    Ok(match i.opcode() {
                        extops::NEW_TABLE => {
                            let (items, keys) = ((i.aux >> 16) as usize, (i.aux & 65535) as usize);
                            if items != 0 && keys == 0 {
                                pending = Some((a, items));
                                Some(M::Dense { dst: a, first: None, count: items, policy: ONE_BASED, integer_only: false })
                            } else if items == 0 && keys != 0 {
                                Some(M::Dictionary { dst: a, capacity: keys, first: None })
                            } else { return Err("Lua table requires a proven dense or keyed shape".into()); }
                        }
                        _ => match i.op() {
                            Some(Op::GetField) => Some(M::Lookup { dst: a, map: b, key: name()? }),
                            Some(Op::SetField) => Some(M::Insert { src: a, map: b, key: name()? }),
                            Some(Op::Len) => Some(M::Length { dst: a, base: b }),
                            _ => None,
                        },
                    })
                })?;
                if pending.is_some() { return Err("incomplete Lua list".into()); }
                continue;
            }
            // The one non-dynamic guard accepted by this binding is BcType::Table.
            compiler.add_with_fields(self, &p, 0..usize::from(p.nparams), 1 << 5, |i, fields| {
                fields.keyed(i, |k| {
                    let Value::Str(key) = p.consts.get(k)? else { return None };
                    std::str::from_utf8(key.as_bytes()).ok()
                })
            })?;
        }
        Ok(())
    }

    /// Load a bytecode image as a function in the current global environment; also returns
    /// the chunk name it was compiled under.
    pub fn load_image(&mut self, bytes: &[u8]) -> LResult<(Value, String)> {
        #[cfg(feature = "jit")]
        let (bc, native) = match lumen_vm::bytecode::jit::aot::parts(bytes) {
            Ok((lumen_common::aot::Language::Luau, bc, meta)) => (bc, Some((bytes, meta))),
            Ok(_) => return Err(LuauError::rt("not a Luau image")),
            Err(_) => (bytes, None),
        };
        #[cfg(not(feature = "jit"))]
        let bc = bytes;
        let interned = InternScope::new();
        let (p, chunk) = crate::image::decode(bc).map_err(LuauError::rt)?;
        drop(interned);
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
        let interned = InternScope::new();
        let a = crate::image::decode(&bc).map_err(LuauError::rt)?.0;
        let b = crate::image::decode(&bc).map_err(LuauError::rt)?.0;
        drop(interned);
        self.prepare_prototype(&a);
        self.prepare_prototype(&b);
        let (fp, version) = (crate::image::fingerprint(), crate::image::lumen_version());
        aot::encode(self, lumen_common::aot::Language::Luau, version, fp, &bc, &aot::tree(&a), &aot::tree(&b)).map_err(LuauError::rt)
    }

    /// Honor eager compilation on load where available, including nested functions.
    fn prepare_prototype(&mut self, p: &Proto<Runtime>) {
        #[cfg(feature = "jit")]
        if apply_hints(p, self.native_all) {
            bc::jit::compile_now(self, p);
        }
        #[cfg(not(feature = "jit"))]
        apply_hints(p, false);
        for child in p.protos.iter() {
            self.prepare_prototype(child);
        }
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
        new_function(p, Vec::new(), Some(env))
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

    /// Run `f(args...)` as the main thread (upstream runs scripts with `lua_resume`, so they are
    /// yieldable; `coroutine.running()` is nil there as on upstream's main thread). A yield out
    /// of it is an error.
    pub fn run_main(&mut self, f: Value, args: &[Value]) -> LResult<Vec<Value>> {
        self.run_main_with(f, args, |_| Err(LuauError::thrown(Value::str("thread yielded unexpectedly"))))
    }

    /// [`Runtime::run_main`], calling `on_yield` each time the script yields (with the main
    /// thread suspended, so its frames can be inspected) and then resuming it with no values.
    pub fn run_main_with(
        &mut self,
        f: Value,
        args: &[Value],
        mut on_yield: impl FnMut(&mut Runtime) -> LResult<()>,
    ) -> LResult<Vec<Value>> {
        let co = new_coroutine(f);
        let Value::Thread(g) = &co else { unreachable!() };
        let prev = self.main_co.replace(g.clone());
        let mut r = resume(self, g, args);
        while r.is_ok() && co_status(g) == CoStatus::Suspended {
            if let Err(e) = on_yield(self) {
                self.main_co = prev;
                return Err(e);
            }
            r = resume(self, g, &[]);
        }
        self.main_co = prev;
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
    rt.enter_ccall()?;
    let th = rt.th;
    let in_native = std::mem::replace(&mut rt.in_native, false);
    // SAFETY: `th` is the live current thread; nothing else uses it while the call runs.
    let r = bc::call(rt, unsafe { &mut *th }, f.clone(), args);
    rt.in_native = in_native;
    rt.cnest -= 1;
    rt.th = th;
    // SAFETY: as above.
    let t = unsafe { &mut *th };
    match r {
        Ok(rets) => {
            out.extend_from_slice(t.rets(rets));
            t.pop_rets(rets);
            Ok(())
        }
        Err(e) => Err(LuauError {
            value: e,
            kind: ErrKind::Passing,
        }),
    }
}

// ---- coroutines ----------------------------------------------------------------------------------

pub fn new_coroutine(f: Value) -> Value {
    Value::Thread(alloc(ObjKind::Thread(crate::obj::Thread {
        func: f,
        status: CoStatus::Fresh,
        th: None,
        err: None,
        finalizers: Vec::new(),
        finishing: None,
        cont: None,
        dead_frames: Vec::new(),
        broken: false,
        break_result: None,
    })))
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
pub fn resume(rt: &mut Runtime, g: &Gc<Obj>, args: &[Value]) -> Result<Vec<Value>, Value> {
    let (status, func, th, cont, was_broken) = {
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
        if rt.cnest >= MAX_NATIVE_DEPTH {
            return Err(Value::str("C stack overflow"));
        }
        t.status = CoStatus::Active;
        (s, t.func.clone(), t.th.take(), t.cont.take(), std::mem::take(&mut t.broken))
    };
    let mut th = th.unwrap_or_else(|| {
        let mut t = Box::new(VmThread::new());
        t.set_yieldable(true);
        t.set_max_depth(MAX_CALLS);
        t
    });
    rt.cnest += 1;
    rt.dead_frames.clear();
    let prev = rt.th;
    rt.co_stack.push(g.clone());
    rt.th = &mut *th;
    let r = if status == CoStatus::Fresh {
        let f = match &func {
            Value::Function(fg) if matches!(&fg.borrow().kind, ObjKind::Native(_)) => {
                let tramp = rt.lib.as_ref().expect("built-ins").tramp.clone();
                new_function(tramp, vec![func.clone()], None)
            }
            _ => func,
        };
        match th.prepare(rt, f, args) {
            Ok(()) => bc::run(rt, &mut th, None),
            Err(e) => Err(e),
        }
    } else {
        match rt.pending_resume_error.take() {
            Some(e) => {
                rt.err_kind = ErrKind::Thrown;
                bc::run(rt, &mut th, Some(e))
            }
            None => match cont.map(|c| c(rt, args)) {
                Some(Err(e)) => {
                    rt.err_kind = e.kind;
                    bc::run(rt, &mut th, Some(e.value))
                }
                Some(Ok(vals)) => {
                    if std::mem::take(&mut rt.yield_req) {
                        // The continuation suspended again (a resumed coroutine broke again).
                        rt.yielded = vals;
                        Ok(Exit::Suspend(Suspend::Yield(Value::Nil)))
                    } else {
                        th.deliver_resume(&vals);
                        bc::run(rt, &mut th, None)
                    }
                }
                None => {
                    th.deliver_resume(args);
                    bc::run(rt, &mut th, None)
                }
            },
        }
    };
    rt.th = prev;
    rt.co_stack.pop();
    rt.cnest -= 1;
    let cont = rt.yield_cont.take();
    let by = std::mem::take(&mut rt.break_yield);
    let broke = matches!(r, Ok(Exit::Suspend(Suspend::Yield(_)))) && (th.suspended_in_debugger() || by);
    let (status, res) = match r {
        Ok(Exit::Return(n)) => {
            let top = th.top();
            let vals = (top - n..top).map(|i| th.slot(i).clone()).collect();
            (CoStatus::Dead, Ok(vals))
        }
        Ok(Exit::Suspend(Suspend::Yield(_))) => (CoStatus::Suspended, Ok(std::mem::take(&mut rt.yielded))),
        Ok(Exit::Suspend(_)) => (CoStatus::Dead, Err(Value::str("unexpected suspension"))),
        Err(e) => (CoStatus::Dead, Err(e)),
    };
    let mut o = g.borrow_mut();
    if let ObjKind::Thread(t) = &mut o.kind {
        t.status = status;
        t.broken = broke;
        if was_broken {
            t.break_result = Some(res.clone());
        }
        if status == CoStatus::Suspended {
            t.th = Some(th);
            t.cont = cont;
        } else {
            th.reset();
            if let Err(e) = &res {
                t.err = Some(e.clone());
                t.dead_frames = std::mem::take(&mut rt.dead_frames);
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

impl Runtime {
    fn env_value(&self, cl: &Closure<Runtime>) -> Value {
        Value::Table(env_of(cl).cloned().unwrap_or_else(|| self.globals.clone()))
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

    const DYNAMIC_NUMBER_PARAMS: bool = true;
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 2,
        nil_tag: 0,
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
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
        // Strings (`StrCore`) and objects (`Gc`) both count in a saturating `u32` at the start of
        // the allocation their handle points to.
        rc: Some(RcSpec {
            tags: 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9 | 1 << 10 | 1 << 11 | 1 << 12,
            offset: 0,
            wide: false,
            sticky: true,
        }),
        // Upvalue cells are `Userdata` handles; `GetCell` / `GetUpvalCell` only ever see cells.
        cell: Some(CellSpec {
            tag: 7,
            offset: cell_offset,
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
    const JIT_TABLE: Option<TableSpec> = Some(TableSpec {
        tag: 5,
        borrow: Some(borrow_offset),
        write_ok: &[
            NO_META,
            Zero {
                offset: readonly_offset,
                width: Width::U8,
            },
        ],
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
            extops::NEW_TABLE | extops::TO_STRING | extops::GET_IMPORT | extops::NEW_CLASS | extops::GET_UDATA_FIELD => Some((a, 1)),
            extops::GET_PRIVATE => Some((a, 2)),
            extops::SET_LIST | extops::CLASS_METHOD | extops::SET_PRIVATE => None,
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
        matches!(v.tag(), 0..=3 | 8)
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
            ArithOp::Pow => a.powf(b),
        })
    }

    fn arith_slow(&mut self, th: &mut VmThread, op: ArithOp, a: Value, b: Value) -> Result<Value, Value> {
        self.th = th;
        let tm = match op {
            ArithOp::Add => Tm::Add,
            ArithOp::Sub => Tm::Sub,
            ArithOp::Mul => Tm::Mul,
            ArithOp::Div => Tm::Div,
            ArithOp::IDiv => Tm::IDiv,
            ArithOp::Mod => Tm::Mod,
            ArithOp::Pow => Tm::Pow,
        };
        let r = ops::arith(self, tm, &a, &b);
        self.lr(r)
    }

    fn neg_slow(&mut self, th: &mut VmThread, a: Value) -> Result<Value, Value> {
        self.th = th;
        let r = ops::unm(self, &a);
        self.lr(r)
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
                    let (x, y) = (x.as_bytes(), y.as_bytes());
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
        self.th = th;
        let r = match op {
            CmpOp::Eq => ops::eq(self, &a, &b),
            CmpOp::Ne => ops::eq(self, &a, &b).map(|t| !t),
            CmpOp::Lt => ops::lt(self, &a, &b),
            CmpOp::Le => ops::le(self, &a, &b),
            CmpOp::Gt => ops::lt(self, &b, &a),
            CmpOp::Ge => ops::le(self, &b, &a),
        };
        self.lr(r)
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
        self.th = th;
        let r = ops::len(self, &v);
        self.lr(r)
    }

    #[inline(always)]
    fn gc_step(&mut self) {
        self.gc_check();
    }

    const SAFEPOINTS: bool = true;

    // A breakpoint set while the function runs (from a metamethod or a native it calls) patches
    // its bytecode in place, which a native activation already past its entry does not see:
    // with a debugger attached everything runs in the interpreter.
    #[cfg(feature = "jit")]
    fn jit_mode(&self) -> JitMode {
        if self.debug.attached() {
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
        if n == 2 {
            if let (Value::Str(a), Value::Str(b)) = (th.slot(first), th.slot(first + 1)) {
                let s = ByteStr::join(a, b);
                self.gc_debt(s.len());
                return Ok(Value::Str(s));
            }
        }
        if (first..first + n).all(|i| matches!(th.slot(i), Value::Str(_) | Value::Num(_))) {
            let s = ops::concat_plain((first..first + n).map(|i| th.slot(i)));
            self.gc_debt(s.len());
            return Ok(Value::Str(s));
        }
        let vals: Vec<Value> = (first..first + n).map(|i| th.slot(i).clone()).collect();
        self.th = th;
        let r = ops::concat_all(self, &vals);
        if let Ok(Value::Str(s)) = &r {
            self.gc_debt(s.len());
        }
        self.lr(r)
    }

    // ---- tables ---------------------------------------------------------------------------------

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        let Value::Table(g) = obj else { return None };
        table_read(g, key, None)
    }

    fn get_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value) -> Result<Value, Value> {
        self.th = th;
        let r = ops::index(self, &obj, &key);
        self.lr(r)
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        if let Value::Table(g) = obj {
            let mut t = table_mut(g);
            if t.readonly || t.meta.is_some() {
                return false;
            }
            return t.set(key.clone(), val.clone()).is_ok();
        }
        false
    }

    fn set_index_slow(&mut self, th: &mut VmThread, obj: Value, key: Value, val: Value) -> Result<(), Value> {
        self.th = th;
        let r = ops::set_index(self, &obj, &key, val);
        self.lr(r)
    }

    #[inline]
    fn get_field_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Table(g) = obj else { return None };
        table_read(g, name, Some(ic))
    }

    fn get_field_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        self.th = th;
        let r = ops::index(self, &obj, name);
        self.lr(r)
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        if let (Value::Table(g), Value::Str(k)) = (obj, name) {
            let mut t = table_mut(g);
            if t.readonly || t.meta.is_some() {
                return false;
            }
            return t.set_str_hint(k, val.clone(), hint(ic)).is_ok();
        }
        false
    }

    fn set_field_slow(
        &mut self,
        th: &mut VmThread,
        obj: Value,
        name: &Value,
        val: Value,
        _: &Cell<Ic>,
    ) -> Result<(), Value> {
        self.th = th;
        let r = ops::set_index(self, &obj, name, val);
        self.lr(r)
    }

    #[inline]
    fn get_method_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        let Value::Str(k) = name else { return None };
        let v = match obj {
            Value::Table(g) => table(g).get_str_hint(k, hint(ic)),
            Value::Str(_) => {
                let mt = self.type_meta[4].as_ref()?;
                let idx = table(mt).get_tm(Tm::Index);
                match &idx {
                    Value::Table(lib) => table(lib).get_str_hint(k, hint(ic)),
                    _ => return None,
                }
            }
            _ => return None,
        };
        (!v.is_nil()).then_some(v)
    }

    fn get_method_slow(&mut self, th: &mut VmThread, obj: Value, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        self.th = th;
        if !matches!(obj, Value::Table(_)) {
            let tm = ops::get_tm(self, &obj, Tm::Namecall);
            if !tm.is_nil() {
                // `__namecall` (non-table receivers): call it with the method name as the
                // namecall atom ([`Runtime::namecall_atom`]).
                return Ok(crate::obj::new_native("namecall", namecall_bound, vec![tm, name.clone()]));
            }
        }
        let r = match ops::index(self, &obj, name) {
            Ok(Value::Nil) => Err(self.method_error(&obj, name)),
            r => r,
        };
        self.lr(r)
    }

    fn get_global_fast(&mut self, name: &Value, ic: &Cell<Ic>) -> Option<Value> {
        table_read(&self.globals, name, Some(ic))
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
        let t = table(env);
        let v = t.get_str_hint(k, hint(ic));
        if !v.is_nil() || t.meta.is_none() {
            return Some(v);
        }
        None
    }

    fn get_global_slow_in(&mut self, th: &mut VmThread, cl: &Closure<Self>, name: &Value, _: &Cell<Ic>) -> Result<Value, Value> {
        self.th = th;
        let env = self.env_value(cl);
        let r = ops::index(self, &env, name);
        self.lr(r)
    }

    #[inline(always)]
    fn set_global_fast_in(&mut self, cl: &Closure<Self>, name: &Value, val: &Value, ic: &Cell<Ic>) -> bool {
        match env_of(cl) {
            Some(env) => {
                let env = Value::Table(env.clone());
                self.set_field_fast(&env, name, val, ic)
            }
            None => false,
        }
    }

    fn set_global_slow_in(
        &mut self,
        th: &mut VmThread,
        cl: &Closure<Self>,
        name: &Value,
        val: Value,
        _: &Cell<Ic>,
    ) -> Result<(), Value> {
        self.th = th;
        let env = self.env_value(cl);
        let r = ops::set_index(self, &env, name, val);
        self.lr(r)
    }

    // ---- cells and closures -------------------------------------------------------------------

    fn new_cell(&mut self, v: Value) -> Value {
        Value::Userdata(alloc(ObjKind::Upval(Upval { value: v })))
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
    fn cell_set(cell: &Value, v: Value) {
        if let Value::Userdata(g) = cell {
            // SAFETY: as `cell_get`.
            if let ObjKind::Upval(u) = unsafe { &mut (*(**g).as_ptr()).kind } {
                u.value = v;
            }
        }
    }

    fn new_closure(&mut self, c: Closure<Self>) -> Value {
        self.gc_object();
        let env = Some(self.globals.clone());
        Value::Function(alloc(ObjKind::Closure(LuauFn { cl: c, env })))
    }

    fn new_closure_in(&mut self, parent: &Closure<Self>, c: Closure<Self>) -> Value {
        self.gc_object();
        let env = env_of(parent).cloned().or_else(|| Some(self.globals.clone()));
        Value::Function(alloc(ObjKind::Closure(LuauFn { cl: c, env })))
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
        let (nf, name) = match unsafe { &payload(&g).kind } {
            ObjKind::Native(n) => (n.f, n.name),
            _ => unreachable!("call_native on a Luau function"),
        };
        let mut args = self.bufs.pop().unwrap_or_default();
        args.extend_from_slice(th.args(&call));
        let mut out = self.bufs.pop().unwrap_or_default();
        let prev = self.callee.replace(g);
        let prev_native = std::mem::replace(&mut self.in_native, true);
        let r = nf(self, &args, &mut out);
        self.in_native = prev_native;
        self.callee = prev;
        args.clear();
        self.bufs.push(args);
        let res = match r {
            Ok(()) => {
                if std::mem::take(&mut self.yield_req) {
                    self.yielded = std::mem::take(&mut out);
                    Ok(NativeRet::Yield(0))
                } else {
                    let n = out.len();
                    for v in out.drain(..) {
                        th.push(v);
                    }
                    Ok(NativeRet::Return(n))
                }
            }
            Err(e) => {
                if e.kind != ErrKind::Passing {
                    self.trace.clear();
                    self.trace.push(format!("[C] function {name}"));
                    self.trace_native = true;
                }
                self.err_kind = e.kind;
                Err(e.value)
            }
        };
        self.bufs.push(out);
        res
    }

    fn call_other(&mut self, th: &mut VmThread, call: NativeCall) -> Result<CallOther, Value> {
        self.th = th;
        let f = th.slot(call.func).clone();
        let tm = ops::get_tm(self, &f, Tm::Call);
        if tm.is_nil() {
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
                let r = self.call(&it, std::slice::from_ref(&f));
                let mut vals = self.lr(r)?.into_iter();
                let g = vals.next().unwrap_or_default();
                if g.is_nil() {
                    let e = LuauError::rt("attempt to call a nil value");
                    return Err(self.raise(e));
                }
                th.set_slot(a, g);
                th.set_slot(a + 1, vals.next().unwrap_or_default());
                th.set_slot(a + 2, vals.next().unwrap_or_default());
                return Ok(());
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
                    let e = LuauError::rt("invalid key to 'next'");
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

    // ---- extension ops --------------------------------------------------------------------------

    fn ext_len(op: u8, _: u32) -> usize {
        extops::ext_len(op)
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
                    v => {
                        self.th = th;
                        let r = ops::tostring(self, &v);
                        self.lr(r)?
                    }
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
                    self.th = th;
                    let mut v = Value::Table(env);
                    for n in &cx.proto.consts[k + 1..=k + i.c()] {
                        let x = ops::index(self, &v, n);
                        v = self.lr(x)?;
                    }
                    th.set_slot(r(i.a()), v);
                }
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
                    Some(v) => v,
                    None => ops::index(self, &obj, &key),
                };
                let v = self.lr(v)?;
                th.set_slot(r(i.a()), v);
            }
            extops::NEW_CLASS | extops::CLASS_METHOD | extops::GET_PRIVATE | extops::SET_PRIVATE => {
                self.th = th;
                return crate::class::ext(self, th, &cx).map_err(|e| self.raise(e));
            }
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }

    // ---- errors ---------------------------------------------------------------------------------

    fn for_coerce(&mut self, v: &Value) -> Option<f64> {
        crate::ops::to_number(v)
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
                    "attempt to yield across metamethod/C-call boundary".to_string()
                } else {
                    "attempt to yield from outside a coroutine".to_string()
                }
            }
            VmError::BadOp(op) => format!("invalid opcode {op}"),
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

/// `xpcall`'s check of its handler argument (a nil handler counts as missing).
#[lumen_bind::op(name = "xpcall")]
fn xpcall_check(h: Value) -> LResult<()> {
    match h {
        Value::Function(_) => Ok(()),
        Value::Nil => Err(LuauError::rt("missing argument #2 to 'xpcall' (function expected)")),
        o => Err(LuauError::rt(format!(
            "invalid argument #2 to 'xpcall' (function expected, got {})",
            o.type_name()
        ))),
    }
}

fn is_oom(v: &Value) -> bool {
    matches!(v, Value::Str(s) if s.as_bytes() == b"not enough memory")
}

/// The method `get_method_slow` returns for a `__namecall` receiver: upvalues `[tm, name]`.
fn namecall_bound(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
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

#[cfg(feature = "llvm")]
fn import_pair(p: &bc::Proto<Runtime>, k: usize) -> Option<(&str, &str)> {
    let name = |index: usize| match p.consts.get(index) {
        Some(Value::Str(s)) => std::str::from_utf8(s.as_bytes()).ok(),
        _ => None,
    };
    Some((name(k + 1)?, name(k + 2)?))
}
