//! JS on the shared register loop and JIT of `lumen_vm::bytecode`. See `docs/lumen-vm.md`
//! ("JS on the shared loop").
//!
//! A compiled [`Chunk`] is translated to a shared prototype on its first run ([`closure`]); a
//! chunk that does not translate (a generator or async body, a frame
//! too large for the register file) runs on the parent module's stack interpreter, which also
//! carries out the ops the translation leaves to it (`ext::OP`). Calls between JS functions go
//! through the engine's call path (`Interp::call`), which enters the callee's prototype on a
//! thread of its own ([`run_frame`]), or enter it directly on the caller's thread
//! ([`enter_direct`]).

#[cfg(feature = "jit")]
mod emit;
mod ext;
pub(crate) mod image;
mod lang;
#[cfg(feature = "jit")]
mod native_call;
mod translate;
#[cfg(feature = "aot-lowering")]
mod class;
#[cfg(feature = "aot-map-lowering")]
mod number_map;
#[cfg(feature = "aot-dynamic")]
mod dynamic;
#[cfg(feature = "aot-dynamic")]
pub(crate) use dynamic::compile as compile_dynamic;
#[cfg(all(feature = "aot-lowering", not(feature = "aot-control")))]
pub(crate) use class::lower as managed_class;
#[cfg(feature = "aot-control")]
mod managed;
#[cfg(feature = "aot-control")]
pub(crate) use managed::managed_unit;

use std::rc::Rc;

use lumen_vm::bytecode::{call_closure, call_closure_with, Closure, FrameEntry};

pub use lang::JsLang;
use lang::JsThread;

use super::Chunk;
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::Value;

fn log_bails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_JS_LOOP_LOG").is_some())
}

/// A JS frame running on the shared loop: what its extension ops need besides registers,
/// and for a frame entered by a direct call (see [`enter_direct`]) the engine state it saved.
pub(crate) struct Frame {
    chunk: *const Chunk,
    /// Owned when `F_OWNED`; else the callee's own environment, which the function object in
    /// the frame's callee slot keeps alive for the call.
    env: std::mem::ManuallyDrop<Env>,
    /// `F_*`.
    bits: u8,
    saved_nt: Option<Value>,
}

/// [`Frame::bits`]: the environment is owned, the frame was entered by a direct call, it is a
/// `[[Construct]]`, and the engine flags the entry saved (`constructing`, `strict`, `tco_ok`,
/// `in_field_init_code`, `in_async_gen_body`).
const F_OWNED: u8 = 1 << 0;
const F_DIRECT: u8 = 1 << 1;
const F_CONSTRUCT: u8 = 1 << 2;
const F_CTOR: u8 = 1 << 3;
const F_STRICT: u8 = 1 << 4;
const F_TCO: u8 = 1 << 5;
const F_FIELD_INIT: u8 = 1 << 6;
const F_AGB: u8 = 1 << 7;

#[inline(always)]
fn bit(on: bool, b: u8) -> u8 {
    if on {
        b
    } else {
        0
    }
}

impl Frame {
    fn root(chunk: &Chunk, env: Env) -> Frame {
        Frame {
            chunk: chunk as *const Chunk,
            env: std::mem::ManuallyDrop::new(env),
            bits: F_OWNED,
            saved_nt: None,
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.bits & F_OWNED != 0 {
            // SAFETY: an owned environment is dropped once, here.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.env) };
        }
    }
}

thread_local! {
    /// Direct calls are off: a second realm exists (calls may switch realms).
    static NO_DIRECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A realm was registered (`live` realms now): from the second one on, JS calls on this thread take the engine's call path.
pub(crate) fn realms_changed(live: usize) {
    if live > 1 {
        NO_DIRECT.with(|c| c.set(true));
        #[cfg(feature = "jit")]
        invalidate_direct();
        ANY_NO_DIRECT.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Bumped whenever [`direct_closure`] may answer differently for a function it resolved
/// (`Lang::jit_call_epoch`: native call sites then resolve again).
#[cfg(feature = "jit")]
static CALL_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(feature = "jit")]
pub(crate) fn invalidate_direct() {
    CALL_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "jit")]
pub(super) fn call_epoch() -> *const u32 {
    CALL_EPOCH.as_ptr()
}

/// The interpreter's shared-loop state.
#[derive(Default)]
pub(crate) struct State {
    /// Idle threads (one per nested run).
    threads: Vec<JsThread>,
    frames: Vec<Frame>,
    /// The innermost frame's environment (an `Env`'s bits, 0 with no frame), which native code
    /// reads names under (see `lang::name_read`).
    #[cfg(feature = "jit")]
    pub(crate) cur_env: usize,
    /// A non-throw completion travelling as the uncatchable `Empty` (see `JsLang::abrupt`).
    abrupt: Option<Abrupt>,
    /// The operand buffer of generic ops.
    scratch: Vec<Value>,
    /// The next direct frame is a `[[Construct]]` (set by `ext::NEW_PREP`).
    construct_next: bool,
    /// The debugger attached to JS on the shared loop (`debugger;` stops in it).
    pub(crate) debug: lumen_vm::bytecode::debug::DebugSlot<JsLang>,
}

impl State {
    #[inline]
    fn push_frame(&mut self, f: Frame) {
        #[cfg(feature = "jit")]
        {
            self.cur_env = env_bits(&f.env);
        }
        self.frames.push(f);
    }

    #[inline]
    fn pop_frame(&mut self) -> Option<Frame> {
        let f = self.frames.pop();
        #[cfg(feature = "jit")]
        {
            self.cur_env = self.frames.last().map_or(0, |f| env_bits(&f.env));
        }
        f
    }

    /// [`pop_frame`](Self::pop_frame) of the innermost frame, handing out what the exit needs
    /// (bits, chunk, saved `new.target`) so a frame that owns nothing is discarded without
    /// running its drop glue.
    #[inline(always)]
    fn pop_direct(&mut self) -> Option<(u8, *const Chunk, Option<Value>)> {
        let n = self.frames.len();
        let top = self.frames.last_mut()?;
        let (bits, chunk, nt) = (top.bits, top.chunk, top.saved_nt.take());
        if bits & F_OWNED == 0 {
            // SAFETY: the frame's environment is borrowed (never dropped) and `saved_nt` was
            // taken, so nothing is left to drop.
            unsafe { self.frames.set_len(n - 1) };
        } else {
            self.frames.pop();
        }
        #[cfg(feature = "jit")]
        {
            self.cur_env = self.frames.last().map_or(0, |f| env_bits(&f.env));
        }
        Some((bits, chunk, nt))
    }
}

/// Drop `v`, running its drop glue only when it holds a count.
#[inline(always)]
fn discard(v: Value) {
    if matches!(v, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_)) {
        std::mem::forget(v);
    } else {
        drop(v);
    }
}

/// `*slot = v` without the drop glue call when the old value holds no count.
#[inline(always)]
fn store(slot: &mut Value, v: Value) {
    // SAFETY: `slot` is a valid, initialised value; `put` drops the old one only when counted.
    unsafe { put(slot, v) }
}

/// Write `v` over register `p`, running the old value's drop glue only when it holds a count
/// (the glue dispatches on the tag through an indirect jump; registers mostly hold trivial
/// values here).
#[inline(always)]
unsafe fn put(p: *mut Value, v: Value) {
    if !matches!(*p, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_)) {
        std::ptr::drop_in_place(p);
    }
    std::ptr::write(p, v);
}

#[cfg(feature = "jit")]
fn env_bits(e: &Env) -> usize {
    const _: () = assert!(std::mem::size_of::<Env>() == std::mem::size_of::<usize>());
    // SAFETY: an `Env` is one pointer; its bits are copied, not the count.
    unsafe { std::mem::transmute_copy::<Env, usize>(e) }
}

/// The chunk's shared-loop function, translating it on first use.
#[inline]
pub(crate) fn closure(chunk: &Chunk) -> Option<&Closure<JsLang>> {
    chunk.shared.get_or_init(|| make(chunk)).as_deref()
}

/// Preserve the original call sites while the source and VM-to-JS PC map
/// are both live. Other instructions carry the enclosing function's line.
#[cfg(feature = "llvm")]
pub(crate) fn source_lines(chunk: &Chunk, first: u32, line: impl Fn(u32) -> u32) {
    chunk.shared.get_or_init(|| {
        let mut c = make(chunk)?;
        let p = Rc::get_mut(&mut c.proto)?;
        assign_lines(chunk, p, first, line);
        Some(c)
    });
}

#[cfg(feature = "llvm")]
fn assign_lines(chunk: &Chunk, p: &mut lumen_vm::bytecode::Proto<JsLang>, first: u32, line: impl Fn(u32) -> u32) {
    let mut lines = vec![(0, first)];
    for (pc, op) in chunk.ops.iter().enumerate() {
        if !super::positions::is_site(op) {
            continue;
        }
        let at = line(chunk.call_site_pos(pc));
        if at != 0 && at != first {
            lines.push((p.data.pc_map[pc], at));
            lines.push((p.data.pc_map[pc + 1], first));
        }
    }
    p.lines = lines.into_boxed_slice();
}

/// Mutable global bindings or module effects would invalidate the proof.
#[cfg(any(feature = "aot-control", feature = "aot-suspension", feature = "aot-map-lowering"))]
pub(crate) fn declared_functions<'a, T>(
    body: &'a [crate::ast::Stmt], identity: impl Fn(&'a Rc<crate::ast::Function>) -> Result<T, String>,
) -> Result<std::collections::BTreeMap<&'a str, T>, String> {
    use crate::ast::Stmt;
    use std::collections::BTreeMap;
    let mut declared = BTreeMap::new();
    for stmt in body {
        let decl = match stmt {
            Stmt::ExportDecl(inner) => &**inner,
            Stmt::Empty => continue,
            other => other,
        };
        let Stmt::FuncDecl(f) = decl else {
            return Err("managed JS calls require closed function declarations".into());
        };
        let name = f.name.as_deref().ok_or("unnamed JS function")?;
        if declared.insert(name, identity(f)?).is_some() {
            return Err(format!("ambiguous managed JS binding {name}"));
        }
    }
    Ok(declared)
}

#[cfg(feature = "aot-suspension")]
pub(crate) fn resumable(
    units: &[(Rc<crate::ast::Function>, Rc<Chunk>, u32, bool)], body: &[crate::ast::Stmt],
    line: impl Fn(u32) -> u32, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
) -> Result<(), String> {
    use super::Op;
    use lumen_vm::{aot_abi as abi, bytecode::jit::llvm::{ResumeBody, ResumeOp}};
    let names = declared_functions(body, |f| {
        units.iter().position(|(g, _, _, _)| Rc::ptr_eq(g, f))
            .ok_or_else(|| "missing bytecode for a resumable JS declaration".to_owned())
    })?;
    let Some(&root) = names.iter().find_map(|(name, n)| compiler.wants_function(name).then_some(n)) else {
        return Err("resumable JS needs a top-level declaration".into());
    };
    let mut protos = Vec::new();
    for (f, chunk, first, _) in units {
        let mode = match (f.is_generator, f.is_async) {
            (true, false) => abi::GENERATOR,
            (false, true) => abi::PROMISE,
            _ => return Err("expected a JS async function or synchronous generator".into()),
        };
        if !plain_parameters(chunk) || chunk.uses_this() || chunk.env_this || f.is_method
            || !chunk.funcs.is_empty() || chunk.ops.iter().any(|op| matches!(op, Op::PushHandler(_))) {
            return Err("resumable JS requires plain parameters and no nested environment or handlers".into());
        }
        let mut p = translate::resumable(chunk)?;
        assign_lines(chunk, &mut p, *first, &line);
        protos.push((p, mode));
    }
    let mut bodies = Vec::new();
    for ((f, chunk, _, cleanup), (p, mode)) in units.iter().zip(&protos) {
        let mut plan = ResumeBody::new(p, 0..f.params.len(), *mode);
        plan.unconditional_cleanup = *cleanup;
        let continuation = |k: usize| -> Result<usize, String> {
            // The returning branch is exactly Return. Any cleanup must be
            // represented explicitly before accepting a different shape.
            let Some([Op::JumpIfFalse(target), Op::Return]) = chunk.ops.get(k+1..k+3) else {
                return Err("yield needs a resumable cleanup".into());
            };
            if *target as usize != k+3 { return Err("unproved yield continuation".into()); }
            Ok(p.data.pc_map[k+3] as usize)
        };
        for (pc, i) in p.insns() {
            let reg = i.a();
            let k = i.aux as usize;
            let op = match i.opcode() {
                translate::ext::OP_EXIT if matches!(chunk.ops.get(k), Some(Op::Throw)) =>
                    ResumeOp::Throw { src: reg },
                translate::ext::OP if matches!(chunk.ops.get(k), Some(Op::Await)) =>
                    ResumeOp::Pause { src: reg, dst: reg, reason: abi::READY_JOB, next: pc + usize::from(i.len) },
                translate::ext::OP if matches!(chunk.ops.get(k), Some(Op::Yield)) =>
                    ResumeOp::Pause { src: reg, dst: reg, reason: abi::YIELDED, next: continuation(k)? },
                #[cfg(feature = "aot-delegation")]
                translate::ext::LOAD_NAME_CALL if *mode == abi::GENERATOR => {
                    let Some(Op::LoadNameForCall(key, _)) = chunk.ops.get(k) else {
                        return Err("invalid generator call binding".into());
                    };
                    let name: &str = &chunk.names[*key as usize];
                    let &target = names.get(name).ok_or("unresolved JS generator")?;
                    let (call, _) = plan.scalar_call(pc, reg + 1)?;
                    let start = p.data.call_site(call).ok_or("missing generator call site")?;
                    let Some([Op::CallWithThis(1), Op::GetIter, Op::StoreLocal(next), Op::StoreLocal(it),
                        Op::Undef, Op::Const(zero), Op::YieldDelegate(slot)]) = chunk.ops.get(start..start+7)
                        else { return Err("expected immediate yield* of a fresh generator".into()) };
                    if it != slot || it.checked_add(1) != Some(*next)
                        || !matches!(chunk.consts.get(*zero as usize), Some(Value::Num(n)) if *n == 0.0) {
                        return Err("unproved JS iterator protocol".into());
                    }
                    plan.delegate(call, target, reg + 2, reg, continuation(start + 6)?);
                    continue;
                }
                _ => continue,
            };
            plan.ops.insert(pc, op);
        }
        bodies.push(plan);
    }
    #[cfg(feature = "aot-delegation")]
    return compiler.add_resume_graph(&bodies, root);
    #[cfg(not(feature = "aot-delegation"))]
    compiler.add_resumable(bodies.swap_remove(root))
}

/// Resolve a property key in its source chunk during native export.
#[cfg(feature = "llvm")]
pub(crate) fn standalone_field<'a>(chunk: &'a Chunk, key: &Value) -> Option<&'a str> {
    let Value::Num(index) = key else { return None };
    if !plain_parameters(chunk) || !index.is_finite() || *index < 0.0 || index.fract() != 0.0 {
        return None;
    }
    chunk.names.get(*index as usize).map(|name| name.as_ref())
}

/// Only fresh, dense literals with fixed integral accesses are eligible.
/// No getters, prototypes, coercions or global bindings are assumed.
#[cfg(feature = "aot-lowering")]
pub(crate) fn managed_body(
    lang: &JsLang, chunk: &Chunk, arity: usize, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
) -> Result<(), String> {
    if !plain_parameters(chunk) || chunk.uses_this() {
        return Err("managed JS requires plain parameters and no receiver".into());
    }
    let p = &closure(chunk).ok_or("missing shared JS closure")?.proto;
    compiler.add_managed(lang, p, 0..arity, None, |_, i| storage_op(chunk, i))
}

#[cfg(feature = "aot-lowering")]
fn storage_op(chunk: &Chunk, i: &lumen_vm::bytecode::Insn)
    -> Result<Option<lumen_vm::bytecode::jit::llvm::ManagedOp>, String>
{
    use lumen_vm::aot_abi::{UTF16, ZERO_BASED};
    use lumen_vm::bytecode::{Op as VmOp, jit::llvm::ManagedOp as M};
    use translate::ext;
    let p = &closure(chunk).ok_or("missing shared JS closure")?.proto;
    let dst = i.a();
    if let Some(Value::Str(s)) = M::literal(i).and_then(|k| p.consts.get(k)) {
        let text = s.as_str();
        if text.chars().any(|c| lumen_common::smuggle::smuggled(c).is_some()) {
            return Err("literal requires raw UTF-16 import".into());
        }
        return Ok(Some(M::Text { dst, mode: UTF16, bytes: text.as_bytes().to_vec() }));
    }
    Ok(match i.opcode() {
        ext::OP_LEAF => match chunk.ops.get(i.aux as usize) {
            Some(super::Op::MakeArray(n)) if *n as usize == i.b() && i.c() == 1 => {
                Some(M::Dense { dst, first: Some(dst), count: i.b(), policy: ZERO_BASED, integer_only: false })
            }
            _ => None,
        },
        // Preserve a numeric key across the get and set only after
        // proving the exact array and its in-range literal position.
        ext::OP if i.b() == 2 && i.c() == 2
            && matches!(chunk.ops.get(i.aux as usize), Some(super::Op::ToPropKey)) =>
            Some(M::IndexKey { array: dst, index: dst + 1 }),
        ext::TO_KEY => match chunk.ops.get(i.aux as usize) {
            Some(super::Op::ToPropKeyLocal(base)) =>
                Some(M::IndexKey { array: *base as usize, index: dst }),
            _ => None,
        },
        // Alias requires a value already defined on every incoming edge.
        ext::LOAD_LOCAL => Some(M::Alias { dst, src: i.b() }),
        _ if i.op() == Some(VmOp::GetField)
            && p.consts.get(i.k()).and_then(|v| standalone_field(chunk, v)) == Some("length") =>
            Some(M::Length { dst, base: i.b() }),
        _ => None,
    })
}

/// Preserve the lexical name at a proven call site. A captured slot,
/// reassignment, receiver-dependent function or other extension still
/// fails in the scalar translator.
#[cfg(feature = "llvm")]
pub(crate) fn numeric_body<'a>(
    chunk: &'a Chunk, arity: usize, math: bool,
    state: &std::collections::BTreeMap<String, (u32, bool)>,
    compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
) -> Result<lumen_vm::bytecode::jit::llvm::NumericBody<'a, JsLang>, String> {
    use super::Op;
    use lumen_vm::bytecode::{jit::llvm::{NumericBody, NumericOp, NumericTarget}, Op as VmOp};
    use translate::ext;
    if !plain_parameters(chunk) || chunk.uses_this() {
        return Err("numeric JS functions require plain parameters and no receiver".into());
    }
    let p = &closure(chunk).ok_or("missing numeric JS closure")?.proto;
    let mut body = NumericBody::new(p, 0..arity);
    for (pc, i) in p.insns() {
        let a = i.a();
        match i.opcode() {
            ext::LOAD_NAME_CALL | ext::LOAD_NAME => {
                let (index, dst) = match chunk.ops.get(i.aux as usize) {
                    Some(Op::LoadNameForCall(n, _)) => (*n, a + 1),
                    Some(Op::LoadName(n, _)) => (*n, a),
                    _ => return Err(format!("unresolved captured JS binding at pc {pc}")),
                };
                let name = chunk.names[index as usize].to_string();
                if let Some(&(slot, _)) = state.get(&name) {
                    if dst != a {
                        return Err(format!("{name} is numeric, not callable"));
                    }
                    body.ops.insert(pc, NumericOp::Read { slot });
                    continue;
                }
                let target = if let Some(native) = compiler.native_binding(&name) {
                    native
                } else if math && name == "Math" {
                    NumericTarget::Namespace(name)
                } else {
                    NumericTarget::Function(name)
                };
                body.bind(pc, dst, target);
            }
            ext::STORE_NAME => {
                let Some(Op::StoreNameCached(index, _)) = chunk.ops.get(i.aux as usize) else {
                    return Err(format!("unresolved JS store at pc {pc}"));
                };
                let name: &str = &chunk.names[*index as usize];
                let Some(&(slot, true)) = state.get(name) else {
                    return Err(format!("write to undeclared or immutable JS binding {name}"));
                };
                body.ops.insert(pc, NumericOp::Write { slot });
            }
            ext::OP => {
                match chunk.ops.get(i.aux as usize) {
                    Some(Op::TailCall(n, true) | Op::CallWithThis(n)) => {
                        body.ops.insert(pc, NumericOp::Call {
                            callee: a + 1, first: a + 2, count: *n as usize,
                        });
                    }
                    Some(Op::LoadCallee) => body.bind(pc, a, NumericTarget::Function(p.name.to_string())),
                    Some(Op::Plus) if i.b() == 1 && i.c() == 1 => {
                        body.ops.insert(pc, NumericOp::RequireNumber);
                    }
                    _ => {}
                }
            }
            _ if math && i.op() == Some(VmOp::GetField) => {
                let Some(name) = p.consts.get(i.k()).and_then(|v| standalone_field(chunk, v)) else {
                    continue;
                };
                #[cfg(feature = "aot-builtins")]
                let target = match crate::builtins::math::closed_name(name) {
                    Some(binding) => compiler.math_target(binding)?,
                    None => continue,
                };
                #[cfg(not(feature = "aot-builtins"))]
                let target = match name {
                    "abs" => NumericTarget::Absolute,
                    _ => continue,
                };
                body.ops.insert(pc, NumericOp::Member {
                    base: i.b(), namespace: "Math".into(), target, method: false,
                });
            }
            _ => {}
        }
    }
    Ok(body)
}

/// Only direct parameter bindings can feed the VM's numeric evaluator.
pub(super) fn numeric_leaf(
    chunk: &Chunk,
    c: &Closure<JsLang>,
) -> Option<lumen_vm::bytecode::NumericLeaf<JsLang>> {
    if chunk.uses_this() || !plain_parameters(chunk) {
        return None;
    }
    lumen_vm::bytecode::NumericLeaf::prepare(&c.proto, chunk.n_params.min(chunk.n_slots))
}

/// Slot i holds argument i. Treat type information as a prediction and let
/// the VM check it before unboxing. JavaScript callers can pass any value.
#[cfg(all(feature = "typed", feature = "llvm"))]
pub(crate) fn guard_params(chunk: &Chunk, facts: &crate::typescript::FnTypes) {
    use crate::typescript::{tag, TKind};
    let masks: Vec<u64> = facts.params.iter().take(chunk.n_params).map(|p| match p {
        TKind::Num => u64::from(tag::NUM),
        TKind::Bool => u64::from(tag::BOOL),
        _ => 0,
    }).collect();
    if masks.iter().any(|&m| m != 0) {
        if let Some(c) = closure(chunk) {
            c.proto.set_param_guards(masks);
        }
    }
}

#[cold]
#[inline(never)]
fn make(chunk: &Chunk) -> Option<Box<Closure<JsLang>>> {
    match translate::translate(chunk) {
        Ok(p) => Some(Box::new(Closure {
            proto: Rc::new(p),
            upvals: Box::new([]),
        })),
        Err(why) => {
            if log_bails() {
                eprintln!("[js-loop] bail {}: {why}", chunk.debug_name);
            }
            None
        }
    }
}

/// Run `chunk`'s function `c` with its slots already seeded (`slots`, drained) and `this`
/// bound, in run environment `env`.
#[inline(never)]
pub(crate) fn run_frame(
    i: &mut Interp,
    chunk: &Chunk,
    c: &Closure<JsLang>,
    env: &Env,
    slots: &mut Vec<Value>,
    this_val: Value,
) -> Result<Value, Abrupt> {
    let mut th = i.vm_shared.threads.pop().unwrap_or_default();
    i.vm_shared.push_frame(Frame::root(chunk, env.clone()));
    let args = slots.drain(..).chain(std::iter::once(this_val));
    let lang = JsLang::of(i);
    // SAFETY: the chunk owns `c` and outlives this call.
    let r = unsafe { call_closure(lang, &mut th, c, ExactLen(args, chunk.n_slots + 1)) };
    let out = match r {
        Ok(rets) => {
            let v = th.rets(rets).first().cloned().unwrap_or_default();
            th.pop_rets(rets);
            Ok(v)
        }
        Err(Value::Empty) => Err(i
            .vm_shared
            .abrupt
            .take()
            .unwrap_or_else(|| Abrupt::Throw(Value::Undefined))),
        Err(e) => Err(Abrupt::Throw(e)),
    };
    i.vm_shared.pop_frame();
    i.vm_shared.threads.push(th);
    // The VM has returned past every handler in this body. A derived
    // constructor that returns a primitive or an uninitialized receiver
    // must raise its error in the caller, outside any body-local catch.
    if chunk.is_derived() {
        out.and_then(|v| i.derived_construct_result(env, v))
    } else {
        out
    }
}

/// [`run_frame`] with the parameters written by `seed` straight into the thread's argument
/// window (no intermediate slot vector); `this_val` is moved in.
#[inline(never)]
pub(crate) fn run_frame_seeded(
    i: &mut Interp,
    chunk: &Chunk,
    c: &Closure<JsLang>,
    env: &Env,
    this_val: Value,
    seed: impl FnOnce(&mut super::seed::Seed),
) -> Result<Value, Abrupt> {
    let mut th = i.vm_shared.threads.pop().unwrap_or_default();
    i.vm_shared.push_frame(Frame::root(chunk, env.clone()));
    let lang = JsLang::of(i);
    let n_slots = chunk.n_slots;
    // SAFETY: the chunk owns `c` and outlives this call.
    let r = unsafe {
        call_closure_with(lang, &mut th, c, n_slots + 1, |win| {
            // SAFETY: the window holds `n_slots + 1` default (`undefined`) values, which need no
            // drop, and the seed writes at most `min(n_params, n_slots)` of them.
            super::seed::seed_raw(win.as_mut_ptr(), chunk, seed);
            for &s in &chunk.var_force_resets {
                win[s as usize] = Value::Undefined;
            }
            win[n_slots] = this_val;
        })
    };
    let out = match r {
        Ok(rets) => {
            let v = th.rets(rets).first().cloned().unwrap_or_default();
            th.pop_rets(rets);
            Ok(v)
        }
        Err(Value::Empty) => Err(i
            .vm_shared
            .abrupt
            .take()
            .unwrap_or_else(|| Abrupt::Throw(Value::Undefined))),
        Err(e) => Err(Abrupt::Throw(e)),
    };
    i.vm_shared.pop_frame();
    i.vm_shared.threads.push(th);
    out
}

/// An iterator of a known length.
struct ExactLen<I>(I, usize);

impl<I: Iterator> Iterator for ExactLen<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        self.0.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.1, Some(self.1))
    }
}

impl<I: Iterator> ExactSizeIterator for ExactLen<I> {}

/// The prototype a JS call of function object `o` enters directly on the shared loop (a new
/// frame on the caller's thread, see [`enter_direct`]): an ordinary compiled function whose
/// chunk translated. `None`: the call takes the engine's call path (`Interp::call`).
#[inline]
pub(crate) fn direct_closure(o: &crate::value::Gc) -> Option<&Closure<JsLang>> {
    let b = o.try_borrow().ok()?;
    let crate::value::Callable::User(u) = &b.call else {
        return None;
    };
    let w = u.direct.get() as usize;
    let c = if w != 0 && !ANY_NO_DIRECT.load(std::sync::atomic::Ordering::Relaxed) {
        // Bit 0: the chunk may be read through `f.arguments` (direct only while nothing can).
        if w & 1 != 0 && super::reflect::enabled() {
            return None;
        }
        (w & !1) as *const Closure<JsLang>
    } else {
        resolve_direct_slow(u)?
    };
    // SAFETY: the closure lives in the chunk the function object holds, alive while `o` is.
    Some(unsafe { &*c })
}

/// Some thread has more than one realm (see [`NO_DIRECT`]): the closures cached in function
/// objects are not trusted.
static ANY_NO_DIRECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`direct_closure`] without the cache; caches a closure that stays valid for the function
/// object (its chunk never changes), tagged when `f.arguments` reflection could reach it.
#[cold]
#[inline(never)]
fn resolve_direct_slow(u: &crate::value::UserCallable) -> Option<*const Closure<JsLang>> {
    if NO_DIRECT.with(|c| c.get()) {
        return None;
    }
    let Some(Some(chunk)) = u.func.code.get() else {
        return None;
    };
    // Derived constructors must enter through [[Construct]] and complete
    // in run_frame, never through an ordinary call or an inline allocation.
    if chunk.is_derived() || (chunk.reflect_args && super::reflect::enabled()) {
        return None;
    }
    let c = chunk.shared.get()?.as_deref()? as *const Closure<JsLang>;
    if u.env.try_borrow().map_or(true, |e| e.under_with()) {
        return None;
    }
    u.direct.set((c as usize | chunk.reflect_args as usize) as *const u8);
    Some(c)
}

/// [`Lang::frame_enter`](lumen_vm::bytecode::Lang::frame_enter) for JS: a frame pushed by a
/// direct call gets what `bytecode::enter_frame` gives an inline frame (recursion depth,
/// collector poll, `constructing` / `new.target`, the reflection frame, the bound `this`,
/// strictness flags, the activation environment, `arguments` and the rest parameter). The
/// receiver is the register below the callee. A root frame ([`run_frame`], whose callee slot
/// is empty) was set up by its caller.
pub(crate) fn enter_direct(i: &mut Interp, th: &mut JsThread, at: FrameEntry) -> Result<(), Abrupt> {
    use crate::interpreter::frames::{NO_SITE, SITE_PC};
    use translate::{FN_ARROW, FN_PLAIN, FN_STRICT};
    let fo = match th.slot(at.func) {
        Value::Obj(o) => o as *const crate::value::Gc,
        _ => return Ok(()),
    };
    // SAFETY: the callee slot holds the function for the whole call; nothing below writes it.
    let fo = unsafe { &*fo };
    let fn_ptr = crate::value::Gc::as_ptr(fo) as usize;
    let (data, caller_site) = {
        let mut fr = th.frames();
        let me = fr.next().expect("the entered frame");
        let site = fr
            .next()
            .and_then(|c| c.proto.data.call_site(c.pc))
            .map_or(NO_SITE, |p| SITE_PC | p as u32);
        (&me.proto.data as *const translate::Data, site)
    };
    // SAFETY: the chunk owns the callee's prototype, alive while its frame is.
    let data = unsafe { &*data };
    // A bitwise copy of the callee's environment, owning no count: the function object keeps it.
    let env0 = {
        let b = fo.borrow();
        let crate::value::Callable::User(u) = &b.call else {
            unreachable!("a direct callee is a compiled function")
        };
        if data.fn_flags.get() == 0 {
            data.fn_flags.set(fn_flags_of(u, data.chunk()));
        }
        // SAFETY: see above; never dropped.
        std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&u.env) })
    };
    let flags = data.fn_flags.get();
    let (strict, arrow) = (flags & FN_STRICT != 0, flags & FN_ARROW != 0);
    #[cfg(feature = "profiler")]
    let traced = i.call_trace.is_some();
    #[cfg(not(feature = "profiler"))]
    let traced = false;
    if flags & FN_PLAIN != 0
        && !i.vm_shared.construct_next
        && !traced
        // An arrow has no [[Construct]] and cannot be a class constructor.
        && (arrow || i.class_info.is_empty() || !i.class_info.contains_key(&fn_ptr))
    {
        return enter_plain(i, th, at, data.chunk(), env0, fn_ptr, caller_site, strict, arrow);
    }
    let env0: Env = (*env0).clone();
    let construct = std::mem::take(&mut i.vm_shared.construct_next);
    if !construct && !i.class_info.is_empty() && i.class_info.contains_key(&fn_ptr) {
        let name = match &fo.borrow().call {
            crate::value::Callable::User(u) => u.func.name.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let msg = format!("Class constructor {name} cannot be invoked without 'new'");
        return Err(i.throw("TypeError", &msg));
    }
    i.depth += 1;
    if lumen_vm::exec::over_depth(i.depth, i.max_depth, &mut i.depth_limit) {
        i.depth -= 1;
        return Err(i.throw("RangeError", "Maximum call stack size exceeded"));
    }
    if let Err(e) = i.gc_check_amortized() {
        i.depth -= 1;
        return Err(e);
    }
    let chunk = data.chunk();
    let this_in = std::mem::take(&mut th.window_mut(at.func - 1, at.func)[0]);
    let saved_ctor;
    let mut saved_nt = None;
    if construct {
        saved_ctor = i.constructing;
        saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Obj(fo.clone())));
        drop(std::mem::take(&mut i.pending_new_target));
    } else {
        saved_ctor = std::mem::replace(&mut i.constructing, false);
        if !arrow && !matches!(i.new_target, Value::Undefined) {
            saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Undefined));
        }
    }
    i.fn_frames.push(crate::interpreter::FnFrame {
        fn_ptr,
        coro: i.cur_coro,
        caller_site,
        strict,
        construct,
        extra: None,
    });
    i.cur_site = NO_SITE;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_enter();
    }
    let this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(strict, chunk, this_in, construct)
    } else {
        drop(this_in);
        Value::Undefined
    };
    let saved_strict = std::mem::replace(&mut i.strict, strict);
    let saved_tco = std::mem::replace(&mut i.tco_ok, strict && !construct);
    let saved_field_init = i.in_field_init_code;
    let saved_agb = i.in_async_gen_body;
    if !arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    let (base, nargs, np, ns) = (at.base, at.nargs, chunk.n_params, chunk.n_slots);
    let args = th.window_mut(base, base + nargs.max(ns + 1));
    let env = match &chunk.activation_layout {
        Some(layout) => layout.make_env(chunk, i, &env0, &this_val, &args[..nargs]),
        None => env0,
    };
    let args_obj = match chunk.arguments_slot {
        Some(_) if chunk.virt_base.is_none() => Some(i.make_compiled_arguments_object(&args[..nargs], &env)),
        _ => None,
    };
    let rest = chunk.rest_slot.is_some() || chunk.virt_base.is_some();
    let argv: Vec<Value> = if rest { args[..nargs].to_vec() } else { Vec::new() };
    for v in &mut args[np.min(nargs)..nargs] {
        *v = Value::Undefined;
    }
    let slots = &mut args[..ns];
    if let (Some(s), Some(ao)) = (chunk.arguments_slot, args_obj) {
        slots[s as usize] = Value::Obj(ao);
    }
    if rest {
        chunk.seed_rest(i, slots, &argv);
    }
    for &s in &chunk.var_force_resets {
        slots[s as usize] = Value::Undefined;
    }
    args[ns] = this_val;
    i.vm_shared.push_frame(Frame {
        chunk: chunk as *const Chunk,
        env: std::mem::ManuallyDrop::new(env),
        bits: F_OWNED
            | F_DIRECT
            | bit(construct, F_CONSTRUCT)
            | bit(saved_ctor, F_CTOR)
            | bit(saved_strict, F_STRICT)
            | bit(saved_tco, F_TCO)
            | bit(saved_field_init, F_FIELD_INIT)
            | bit(saved_agb, F_AGB),
        saved_nt,
    });
    Ok(())
}

fn plain_parameters(chunk: &Chunk) -> bool {
    chunk.activation_layout.is_none() && fixed_parameters(chunk)
}

fn fixed_parameters(chunk: &Chunk) -> bool {
    chunk.arguments_slot.is_none()
        && chunk.rest_slot.is_none()
        && chunk.virt_base.is_none()
        && chunk.var_force_resets.is_empty()
}

/// [`translate::Data::fn_flags`] of a function's chunk.
fn fn_flags_of(u: &crate::value::UserCallable, chunk: &Chunk) -> u8 {
    use translate::{FN_ARROW, FN_KNOWN, FN_PLAIN, FN_STRICT};
    let plain = plain_parameters(chunk);
    FN_KNOWN
        | if u.func.is_strict { FN_STRICT } else { 0 }
        | if u.func.is_arrow { FN_ARROW } else { 0 }
        | if plain { FN_PLAIN } else { 0 }
}

/// [`enter_direct`] of a call (not a construct) of a function that builds no environment,
/// `arguments` or rest parameter and resets no slots.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn enter_plain(
    i: &mut Interp,
    th: &mut JsThread,
    at: FrameEntry,
    chunk: &Chunk,
    env: std::mem::ManuallyDrop<Env>,
    fn_ptr: usize,
    caller_site: u32,
    strict: bool,
    arrow: bool,
) -> Result<(), Abrupt> {
    i.depth += 1;
    if lumen_vm::exec::over_depth(i.depth, i.max_depth, &mut i.depth_limit) {
        i.depth -= 1;
        return Err(i.throw("RangeError", "Maximum call stack size exceeded"));
    }
    if let Err(e) = i.gc_check_amortized() {
        i.depth -= 1;
        return Err(e);
    }
    let this_in = std::mem::take(&mut th.window_mut(at.func - 1, at.func)[0]);
    let this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(strict, chunk, this_in, false)
    } else {
        discard(this_in);
        Value::Undefined
    };
    let saved_ctor = std::mem::replace(&mut i.constructing, false);
    let saved_nt = if !arrow && !matches!(i.new_target, Value::Undefined) {
        Some(std::mem::replace(&mut i.new_target, Value::Undefined))
    } else {
        None
    };
    i.fn_frames.push(crate::interpreter::FnFrame {
        fn_ptr,
        coro: i.cur_coro,
        caller_site,
        strict,
        construct: false,
        extra: None,
    });
    i.cur_site = crate::interpreter::frames::NO_SITE;
    let saved_strict = std::mem::replace(&mut i.strict, strict);
    let saved_tco = std::mem::replace(&mut i.tco_ok, strict);
    let saved_field_init = i.in_field_init_code;
    let saved_agb = i.in_async_gen_body;
    if !arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    let (base, nargs, np, ns) = (at.base, at.nargs, chunk.n_params, chunk.n_slots);
    let args = th.window_mut(base, base + nargs.max(ns + 1));
    for v in &mut args[np.min(nargs)..nargs] {
        store(v, Value::Undefined);
    }
    store(&mut args[ns], this_val);
    i.vm_shared.push_frame(Frame {
        chunk: chunk as *const Chunk,
        env,
        bits: F_DIRECT
            | bit(saved_ctor, F_CTOR)
            | bit(saved_strict, F_STRICT)
            | bit(saved_tco, F_TCO)
            | bit(saved_field_init, F_FIELD_INIT)
            | bit(saved_agb, F_AGB),
        saved_nt,
    });
    Ok(())
}

/// [`Lang::frame_leave`](lumen_vm::bytecode::Lang::frame_leave) for JS: the exit half of
/// [`enter_direct`] (`bytecode::leave_frame`'s); a `[[Construct]]` frame returning a
/// non-object returns its instance.
pub(crate) fn leave_direct(i: &mut Interp, th: &mut JsThread, ret: Option<(usize, usize)>) {
    if !in_direct_frame(i) {
        return;
    }
    let (bits, chunk, nt) = i.vm_shared.pop_direct().expect("a direct frame");
    if bits & F_CONSTRUCT != 0 {
        if let (Some((src, n)), Some((func, base))) = (ret, th.frame_func_base()) {
            // SAFETY: the frame's chunk outlives it.
            let ns = unsafe { (*chunk).n_slots };
            let inst = th.slot(base + ns).clone();
            if let (Value::Obj(ctor), Value::Obj(o)) = (th.slot(func), &inst) {
                i.observe_construct_capacity(ctor, o);
            }
            if n >= 1 && !matches!(th.slot(src), Value::Obj(_)) {
                th.window_mut(src, src + 1)[0] = inst;
            }
        }
    }
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_exit(i.fn_frames.len());
    }
    leave_state(i, bits, nt);
}

#[inline]
pub(crate) fn in_direct_frame(i: &Interp) -> bool {
    i.vm_shared.frames.last().is_some_and(|f| f.bits & F_DIRECT != 0)
}

/// Put back the engine state a direct frame (popped) saved when it was entered: its `bits` and
/// saved `new.target`.
#[inline(always)]
fn leave_state(i: &mut Interp, b: u8, nt: Option<Value>) {
    i.strict = b & F_STRICT != 0;
    i.tco_ok = b & F_TCO != 0;
    i.in_field_init_code = b & F_FIELD_INIT != 0;
    i.in_async_gen_body = b & F_AGB != 0;
    let top = i.fn_frames.pop().expect("the frame's call record");
    i.cur_site = top.caller_site;
    i.constructing = b & F_CTOR != 0;
    if let Some(nt) = nt {
        discard(std::mem::replace(&mut i.new_target, nt));
    }
    i.depth -= 1;
}

/// `ext::NEW_PREP` on a direct construct: the instance (`OrdinaryCreateFromConstructor` with
/// `new.target` the callee), when `callee` is entered directly as a constructor.
pub(crate) fn direct_instance(i: &mut Interp, callee: &Value) -> Result<Option<crate::value::Gc>, Abrupt> {
    let Value::Obj(o) = callee else { return Ok(None) };
    if direct_closure(o).is_none() || !super::is_inline_ctor(i, callee) {
        return Ok(None);
    }
    i.materialize_fn(o);
    let own = super::class_fields::own_prototype(o);
    let proto = own.map_or_else(|| i.get_member(callee, "prototype"), Ok)?;
    Ok(Some(instance(i, o, proto)))
}

/// [`direct_instance`] when the constructor's `prototype` is an own data property (nothing
/// runs and nothing throws).
#[cfg(feature = "jit")]
pub(super) fn direct_instance_plain(i: &mut Interp, callee: &Value) -> Option<crate::value::Gc> {
    let Value::Obj(o) = callee else { return None };
    if direct_closure(o).is_none() || !super::is_inline_ctor(i, callee) {
        return None;
    }
    i.materialize_fn(o);
    let proto = super::class_fields::own_prototype(o)?;
    Some(instance(i, o, proto))
}

fn instance(i: &mut Interp, ctor: &crate::value::Gc, proto: Value) -> crate::value::Gc {
    let proto = match proto {
        Value::Obj(p) => p,
        _ => i.object_proto.clone(),
    };
    let capacity = i.learned_construct_capacity(ctor);
    crate::value::Object::new_with_capacity(Some(proto), capacity)
}
