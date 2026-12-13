//! Bytecode region → lumen-codegen IR. See the contract in [`super`].
//!
//! The translator walks the region's ops in pc order, one IR block per bytecode basic block,
//! with an abstract operand stack of typed entries ([`Entry`]) and the region's `Num` / `Bool`
//! locals as IR variables (SSA via the builder's `def_var` / `use_var`). Unboxed arithmetic and
//! comparisons are emitted inline; everything else goes through a speculation guard (exit on
//! failure), a [`super::layout`] fast path, or a [`super::helpers`] call.
//!
//! # Exits
//!
//! Three flavours, all built by [`Tr::emit_exit`] (materialize the stack, write back the SSA
//! locals, return the exit word):
//! - *before* an op (`exit(pc, EXIT_RESUME)` with the op's operands in place): the interpreter
//!   re-executes it. Used whenever a guard fails before anything observable happened.
//! - *after* an op (`exit(pc + 1, EXIT_RESUME)`): the op ran (through a helper) but its result
//!   is not of the kind the following native code speculated on.
//! - *throw* (`exit(pc, EXIT_THROW)`): a helper threw; everything is already in memory.
//!
//! # Merges
//!
//! A basic block entered with a non-empty operand stack from more than one edge takes every
//! entry Boxed (the edges materialize unboxed entries); single-edge blocks inherit the exact
//! entries. SSA locals merge through the builder's variables.
//!
//! # Borrowed entries
//!
//! A `LoadLocal` of a Boxed slot, a captured variable (`LoadCap`), a free name that resolves to
//! a scope binding (`LoadName`), and `this` push an [`Entry::Ref`]: the *address* of the value
//! where it lives, with no clone. Consumers that only read (element / property reads, number
//! operands) use the address directly; every other consumer — and every exit or merge —
//! materializes a clone first ([`Tr::force`]). A slot or `this` address stays valid while the
//! slot is not written; a binding address only until JS runs, so env Refs that survive an op
//! which may run JS are materialized before it ([`Tr::prepare`]).
//!
//! # Region caches and facts
//!
//! Some run-time knowledge lives in IR variables that are reset (to 0) whenever it may have
//! become stale — after every helper that can run JS ([`Tr::call_js`]), and on writes to the
//! slot it depends on: binding addresses (`NamePtr` / `CapPtr` results), `Math` intrinsic
//! guards, and the bounds-check-elimination facts below.
//!
//! # Bounds-check elimination
//!
//! A loop test `i < a.length` (`i` a Num local, `a` a Boxed local, captured variable or binding)
//! records, next to the length it read, a view of `a`'s element storage (base, count, kind; see
//! [`layout::array_view`]) and whether `i` is an integer inside it. An element read `a[i]` while
//! that fact holds loads the element directly ([`layout::view_elem_num`]); the fact dies when
//! `i` or `a` is written or JS runs.

use super::helpers::{self, FastArg, Helper, MathFn, StrStatic};

#[path = "call.rs"]
mod call;
pub(crate) use call::{cap_value_ir, glob_entry_ir, name_store_ir, name_value_ir};
#[path = "inline.rs"]
mod inline;
#[path = "inline_fwd.rs"]
pub(super) mod inline_fwd;
#[path = "inline_general.rs"]
mod inline_general;
#[path = "inline_this.rs"]
mod inline_this;
#[path = "new_plan.rs"]
pub(super) mod new_plan;
#[path = "vector.rs"]
mod vector;
use super::layout;
use super::*;
pub(crate) use crate::bytecode::op_slots;
use crate::bytecode::verify::successors;
use crate::bytecode::{ArithKind, CmpKind, Op, UpdKind};
use lumen_codegen::{
    BinaryOp, Block, CheckedOp, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC,
    MemKind, Signature, Type, UnaryOp, Value as V, Variable,
};
use std::collections::{HashMap, HashSet};

/// A translated region.
pub(crate) struct Built {
    /// `(PTR frame) -> I64 exit word`.
    pub func: lumen_codegen::Function,
    /// Entries `frame.stack` must provide.
    pub max_stack: usize,
    /// The representation chosen for each slot (`chunk.n_slots` long); `Num`/`Bool` slots are
    /// guarded at entry.
    pub kinds: Vec<Kind>,
    /// Region handler sets referenced by `frame.exit_hset` (see the contract in [`super`]).
    pub hsets: Vec<Vec<(usize, usize)>>,
    /// Values the code's identity guards compare against (kept alive with the code).
    pub pins: Vec<Value>,
    /// External addresses, import id `EXT_BASE + index`.
    pub externs: Vec<u64>,
    /// Start pcs of the call sites guarded at every call (their guard exits there).
    pub guarded: Vec<usize>,
    /// Heap cells whose addresses the code embeds (see [`call`]).
    pub boxes: Vec<Box<dyn std::any::Any>>,
    /// The address of a `Cell<usize>` in `boxes` to receive the code's own entry address
    /// (read by direct self-calls that leave through the interpreter), or 0.
    pub self_entry: usize,
    /// Resume points `(pc, depth)` after the `await`s of function code (see [`Tr::entry`]).
    pub resumes: Vec<(usize, usize)>,
    /// Exit pcs (op pc + 1) of ops that speculated a Number result for their consumer (see
    /// [`Tr::want_num`]) and exit on anything else.
    pub num_exits: Vec<usize>,
}

/// Translate the loop `[header, backedge]` of `chunk`, specializing on the current `slots`.
/// `Err` (with a reason for `LUMEN_TIER_LOG`) when the region uses something unsupported.
pub(crate) fn build(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    widen: &[Widen],
    undef_ok: &[bool],
    this_val: &Value,
) -> Result<Built, String> {
    let an = analyze(chunk, header, backedge, false)?;
    let n_slots = chunk.n_slots;
    let mut kinds = vec![Kind::Boxed; n_slots];
    // `Num` slots entered holding `undefined` too (see `Tr::entry`): after entry guards failed
    // on such a slot, every local of the loop (a recursive function enters its loops with the
    // locals of each new call unset, while a compile mid-loop saw them assigned).
    let mut fresh = vec![false; n_slots];
    let lenient = undef_ok.iter().any(|&u| u);
    let unset = unset_at_entry(chunk, header, &an);
    for s in 0..n_slots {
        if an.touched[s] && widen.get(s) != Some(&Widen::Boxed) {
            kinds[s] = slots.get(s).map(Kind::of).unwrap_or(Kind::Boxed);
            let local = s >= chunk.n_params
                && chunk.arguments_slot != Some(s as u16)
                && chunk.rest_slot != Some(s as u16);
            let undef = undef_ok.get(s).copied().unwrap_or(false)
                || (unset[s] && matches!(slots.get(s), Some(Value::Num(_))));
            if (undef || (lenient && local))
                && matches!(slots.get(s), Some(Value::Num(_) | Value::Undefined))
                && (kinds[s] == Kind::Num || undef)
            {
                kinds[s] = Kind::Num;
                fresh[s] = true;
            }
        }
    }
    // Iterator-state slots stay Boxed: a protocol-free for-of state is a Number in the
    // iterator slot (see `bytecode::iter_fast`), stepped in memory by the helpers.
    for op in &chunk.ops[header..=backedge.min(chunk.ops.len() - 1)] {
        match *op {
            Op::IterStepL(a, b) | Op::IterRestL(a, b) => {
                kinds[a as usize] = Kind::Boxed;
                kinds[b as usize] = Kind::Boxed;
                fresh[a as usize] = false;
                fresh[b as usize] = false;
            }
            Op::IterCloseL(s) | Op::IterAbortL(s) => {
                kinds[s as usize] = Kind::Boxed;
                fresh[s as usize] = false;
            }
            _ => {}
        }
    }
    build_region(
        interp, env, chunk, header, backedge, slots, an, kinds, fresh, false, this_val, widen,
    )
}

/// [`build_unit`] with general inlining (see [`inline_general`]). When an inlined body made the
/// translation fail, its call site is marked not to inline and the unit is translated again;
/// a failure no single site is blamed for retranslates without inlining.
#[allow(clippy::too_many_arguments)]
fn build_region(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    an: Analysis,
    kinds: Vec<Kind>,
    fresh: Vec<bool>,
    func_mode: bool,
    this_val: &Value,
    widen: &[Widen],
) -> Result<Built, String> {
    const RETRIES: usize = 3;
    let mut on = inline_general::enabled();
    let mut attempt = 0;
    loop {
        let last = !on;
        let r = build_unit(
            interp,
            env,
            chunk,
            header,
            backedge,
            slots,
            an.clone(),
            kinds.clone(),
            fresh.clone(),
            func_mode,
            this_val,
            widen,
            on,
        );
        let (e, fail) = match r {
            Ok(b) => return Ok(b),
            Err((e, _)) if last => return Err(e),
            Err(x) => x,
        };
        match fail {
            InlineFail::None => return Err(e),
            InlineFail::Sites(sites) if attempt < RETRIES => {
                for (c, pc) in sites {
                    // SAFETY: the failing sites' chunks are the unit's or inlined callees',
                    // kept alive by this compile.
                    unsafe { &*(c as *const Chunk) }.jit.set_no_inline(pc);
                }
                if log_enabled() {
                    eprintln!("[jit] translation with an inlined call failed ({e}): retrying");
                }
            }
            _ => {
                if log_enabled() {
                    eprintln!("[jit] translation with inlined calls failed ({e}): without");
                }
                on = false;
            }
        }
        attempt += 1;
    }
}

/// Why [`build_unit`] failed, as far as general inlining goes.
pub(super) enum InlineFail {
    /// Not because of an inlined body (nothing was inlined).
    None,
    /// In the bodies inlined at these call sites (chunk address, pc).
    Sites(Vec<(usize, usize)>),
    /// With inlined bodies, but not inside one.
    Unit,
}

/// Translate the whole of `chunk` as function code entered at pc 0 (the whole-function tier):
/// the region is every op, the operand stack is empty and no handler is live at entry, and
/// `slots` holds the arguments of the call being entered. Slots that hold a value at entry
/// (parameters, `arguments`, the rest array) are specialized on it and guarded like a loop's
/// locals; locals that start out `undefined` are speculated per [`fn_kinds`]. `widen` forces
/// slots Boxed (an earlier speculation on them failed). Ops the translator does not handle
/// exit to the interpreter, which finishes the call.
/// Ops beyond which a function is left to the loop tier (compile time and code size).
pub(crate) const MAX_FN_OPS: usize = 4000;

pub(crate) fn build_fn(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    slots: &[Value],
    widen: &[Widen],
    not_num: &[bool],
    guess: bool,
    this_val: &Value,
) -> Result<Built, String> {
    let n = chunk.ops.len();
    if n == 0 {
        return Err("empty chunk".into());
    }
    if n > MAX_FN_OPS {
        return Err(format!("function too large ({n} ops)"));
    }
    let an = analyze(chunk, 0, n - 1, true)?;
    let (kinds, fresh) = fn_kinds(chunk, &an, slots, widen, not_num, guess);
    build_region(
        interp,
        env,
        chunk,
        0,
        n - 1,
        slots,
        an,
        kinds,
        fresh,
        true,
        this_val,
        widen,
    )
}

/// The source of the receiver of the `GetElem` at `pc`, when a `LoadLocal` / `LoadName` /
/// `LoadCap` in the same basic block produced it (the key and anything in between only add
/// entries above it).
fn elem_receiver(
    chunk: &Chunk,
    header: usize,
    pc: usize,
    lead: &impl Fn(usize) -> bool,
    name_ref: impl Fn(usize) -> bool,
) -> Option<Src> {
    let mut at = 1usize;
    let mut q = pc;
    loop {
        if q <= header || lead(q) {
            return None;
        }
        q -= 1;
        let (pops, pushes) = chunk.jit_stack_effect(q)?;
        if at < pushes {
            if pushes != 1 {
                return None;
            }
            return match chunk.ops[q] {
                Op::LoadLocal(s) => Some(Src::Slot(s)),
                Op::LoadName(n, _) if name_ref(q) => Some(Src::Name(n)),
                Op::LoadCap(n) => Some(Src::Cap(n)),
                _ => None,
            };
        }
        at = at - pushes + pops;
    }
}

/// Per slot: the [`helpers::ta_code`] and whether it holds a typed array now, extended along the
/// region's `LoadLocal(a); StoreLocal(b)` copies (`b` is fed typed arrays from `a`).
fn ta_slot_info(
    interp: &Interp,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    func_mode: bool,
) -> (Vec<u32>, Vec<bool>) {
    let n = chunk.n_slots;
    let mut kinds: Vec<u32> = (0..n)
        .map(|s| match slots.get(s) {
            Some(Value::Obj(o)) => interp
                .typed_arrays
                .get(&(crate::value::Gc::as_ptr(o) as usize))
                .map_or(0, |t| helpers::ta_code_of(t.kind)),
            _ => 0,
        })
        .collect();
    let mut is_ta: Vec<bool> = (0..n)
        .map(|s| match slots.get(s) {
            Some(Value::Obj(o)) => interp
                .typed_arrays
                .contains_key(&(crate::value::Gc::as_ptr(o) as usize)),
            _ => false,
        })
        .collect();
    if func_mode {
        // The whole-function code compiles at entry, before the locals are set: use what the
        // loop compiles of the chunk saw.
        if let Some(TaSeen(seen)) = chunk.jit.fb_get::<TaSeen>(0) {
            for (s, &k) in seen.iter().enumerate().take(n) {
                if k != 0 && !is_ta[s] {
                    is_ta[s] = true;
                    kinds[s] = k;
                }
            }
        }
        for (s, k) in new_ta_slots(chunk).into_iter().enumerate().take(n) {
            if k != 0 && !is_ta[s] {
                is_ta[s] = true;
                kinds[s] = k;
            }
        }
        return (kinds, is_ta);
    }
    if is_ta.iter().any(|&b| b) {
        let end = backedge.min(chunk.ops.len().saturating_sub(1));
        loop {
            let mut changed = false;
            for pc in header.max(1)..=end {
                if let (Op::LoadLocal(a), Op::StoreLocal(b)) = (chunk.ops[pc - 1], chunk.ops[pc])
                {
                    let (a, b) = (a as usize, b as usize);
                    if a < n && b < n && is_ta[a] && !is_ta[b] {
                        is_ta[b] = true;
                        if kinds[b] == 0 {
                            kinds[b] = kinds[a];
                        }
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let mut seen = chunk
            .jit
            .fb_get::<TaSeen>(0)
            .map_or_else(|| vec![0; n], |t| t.0);
        seen.resize(n, 0);
        for s in 0..n {
            if is_ta[s] {
                seen[s] = kinds[s].max(1);
            }
        }
        chunk.jit.fb_put(0, TaSeen(seen));
    }
    (kinds, is_ta)
}

/// The element kind code of the typed array each local of `chunk` is set to by `new Int8Array(..)`
/// and the like (0 when it is set by anything else, or to different kinds): a hint for the
/// whole-function compile, which sees no locals; the element sites guard the kind.
fn new_ta_slots(chunk: &Chunk) -> Vec<u32> {
    use helpers::ta_code as tc;
    const UNSET: u32 = u32::MAX;
    let mut out = vec![UNSET; chunk.n_slots];
    for (pc, op) in chunk.ops.iter().enumerate() {
        let Op::StoreLocal(s) = *op else { continue };
        let Some(slot) = out.get_mut(s as usize) else {
            continue;
        };
        let code = (|| {
            let Op::New(argc) = *chunk.ops.get(pc.checked_sub(1)?)? else {
                return None;
            };
            let mut need = argc as usize + 1;
            let mut q = pc - 1;
            let mut steps = 0;
            let callee = loop {
                steps += 1;
                q = q.checked_sub(1)?;
                if steps > 24 {
                    return None;
                }
                let (pops, pushes) = chunk.jit_stack_effect(q)?;
                if pushes > need {
                    return None;
                }
                if pushes == need {
                    break q;
                }
                need = need - pushes + pops;
            };
            let Op::LoadName(n, _) = chunk.ops[callee] else {
                return None;
            };
            Some(match &**chunk.names.get(n as usize)? {
                "Int8Array" => tc::I8,
                "Uint8Array" => tc::U8,
                "Uint8ClampedArray" => tc::U8C,
                "Int16Array" => tc::I16,
                "Uint16Array" => tc::U16,
                "Int32Array" => tc::I32,
                "Uint32Array" => tc::U32,
                "Float32Array" => tc::F32,
                "Float64Array" => tc::F64,
                _ => return None,
            })
        })()
        .unwrap_or(0);
        *slot = match *slot {
            UNSET => code,
            k if k == code => k,
            _ => 0,
        };
    }
    for (s, k) in out.iter_mut().enumerate() {
        if *k == UNSET || s < chunk.n_params {
            *k = 0;
        }
    }
    out
}

/// The slots that held typed arrays (with their [`helpers::ta_code`]) in any loop compile of a
/// chunk; [`ChunkJit::fb_get`] feedback.
#[derive(Clone)]
struct TaSeen(Vec<u32>);

/// Ops beyond which [`unset_at_entry`] does not scan the chunk.
const MAX_UNSET_SCAN_OPS: usize = 8000;

/// The locals of `chunk` that may still be `undefined` when the loop at `header` is entered from
/// the chunk's start (a fresh call enters the loop with them unset, however many iterations the
/// compile-triggering call had run): speculating them Number-only would fail the entry guards of
/// the next call and recompile the loop.
fn unset_at_entry(chunk: &Chunk, header: usize, region: &Analysis) -> Vec<bool> {
    let n = chunk.ops.len();
    let mut out = vec![false; chunk.n_slots];
    if header == 0 || n > MAX_UNSET_SCAN_OPS {
        return out;
    }
    let local: Vec<bool> = (0..chunk.n_slots)
        .map(|s| {
            region.touched[s]
                && s >= chunk.n_params
                && chunk.arguments_slot != Some(s as u16)
                && chunk.rest_slot != Some(s as u16)
        })
        .collect();
    let Ok(whole) = analyze(chunk, 0, n - 1, true) else {
        return out;
    };
    let defd = Defd::new(chunk, 0, n - 1, &whole, &local, None);
    for s in 0..chunk.n_slots {
        out[s] = local[s] && defd.maybe_undef(s, header);
    }
    out
}

/// Whether the method-lookup inline cache `cache` (a `GetMethod`'s ways) resolved the name on
/// an object receiver. A string receiver's lookup caches `String.prototype` itself as the
/// receiver (depth 0); any other way means the site's receivers are not (only) strings, so a
/// `String.prototype` method plan chosen by name alone (`v.normalize()` on a vector class)
/// would fail its guard.
fn ic_saw_object(interp: &Interp, chunk: &Chunk, cache: u32) -> bool {
    let sp = interp.string_proto.borrow().props.shape();
    (0..crate::bytecode::PROP_IC_WAYS).any(|k| {
        chunk.caches.peek(cache as usize + k).is_some_and(|st| {
            st.depth != crate::bytecode::IC_EMPTY && (st.depth != 0 || st.recv_shape != sp)
        })
    })
}

/// Function mode: the representation of each slot, and which `Num` slots start out
/// `undefined` (tracked by an [`Tr::undef`] flag instead of an entry guard).
///
/// Slots below `n_params` (and `arguments` / the rest array) hold their value at entry and take
/// its kind. Other locals are `undefined` at every entry; one is speculated `Num` when every
/// write stores a value that is likely a Number (a Number constant, arithmetic, an update, a
/// load of another such slot, an element / property read or a call result) and no op needs it
/// in memory. A wrong guess costs resume exits at the writes, after which the function
/// recompiles with the slot widened. Without `guess` (a guess already failed in this function),
/// element / property reads and call results no longer count as likely Numbers: code that stores
/// objects from calls into several locals would otherwise spend one recompile per local.
/// `not_num` marks locals a loop compile of the chunk saw holding something else: never guessed.
fn fn_kinds(
    chunk: &Chunk,
    an: &Analysis,
    slots: &[Value],
    widen: &[Widen],
    not_num: &[bool],
    guess: bool,
) -> (Vec<Kind>, Vec<bool>) {
    let n_slots = chunk.n_slots;
    let ops = &chunk.ops;
    let widened = |s: usize| widen.get(s) == Some(&Widen::Boxed);
    let mut kinds = vec![Kind::Boxed; n_slots];
    let mut cand = vec![false; n_slots];
    for s in 0..n_slots {
        if !an.touched[s] || widened(s) {
            continue;
        }
        let at_entry = s < chunk.n_params
            || chunk.arguments_slot == Some(s as u16)
            || chunk.rest_slot == Some(s as u16);
        if at_entry {
            kinds[s] = slots.get(s).map(Kind::of).unwrap_or(Kind::Boxed);
        } else {
            cand[s] = !not_num.get(s).copied().unwrap_or(false);
        }
    }
    let reach = |pc: usize| an.depth[pc].is_some();
    // Slots only memory-backed ops may touch.
    for pc in 0..ops.len() {
        if !reach(pc) {
            continue;
        }
        match ops[pc] {
            Op::GetPropLocal(s, ..)
            | Op::SetPropLocalDrop(s, ..)
            | Op::GetElemLocal(s)
            | Op::SetElemLocal(s)
            | Op::SetElemLocalDrop(s)
            | Op::ToPropKeyLocal(s)
            | Op::IterCloseL(s)
            | Op::IterAbortL(s) => cand[s as usize] = false,
            Op::IterStepL(a, b) | Op::IterRestL(a, b) => {
                cand[a as usize] = false;
                cand[b as usize] = false;
            }
            Op::ForInStepL(a, b, c) => {
                cand[a as usize] = false;
                cand[b as usize] = false;
                cand[c as usize] = false;
            }
            _ => {}
        }
    }
    let num_slot = |cand: &[bool], s: u16| cand[s as usize] || kinds[s as usize].is_num();
    loop {
        let mut changed = false;
        for pc in 0..ops.len() {
            if !reach(pc) {
                continue;
            }
            let (dst, ok) = match ops[pc] {
                Op::StoreLocal(s) if cand[s as usize] => {
                    // The producer of the stored value, in the same basic block.
                    let mut q = pc;
                    let ok = loop {
                        if q == 0 || an.leader[q] {
                            break false;
                        }
                        q -= 1;
                        break match ops[q] {
                            Op::Dup => continue,
                            Op::Const(k) => matches!(chunk.consts[k as usize], Value::Num(_)),
                            Op::Add
                            | Op::Sub
                            | Op::Mul
                            | Op::Div
                            | Op::Mod
                            | Op::BitAnd
                            | Op::BitOr
                            | Op::BitXor
                            | Op::Shl
                            | Op::Shr
                            | Op::UShr
                            | Op::Neg
                            | Op::Plus
                            | Op::BitNot => true,
                            Op::GetElem
                            | Op::GetElemLocal(_)
                            | Op::GetProp(..)
                            | Op::GetPropThis(..)
                            | Op::GetPropLocal(..)
                            | Op::Call(_)
                            | Op::CallWithThis(_) => guess,
                            Op::UpdateLocal(_, k) => {
                                !matches!(k, UpdKind::IncDiscard | UpdKind::DecDiscard)
                            }
                            Op::LoadLocal(t) => num_slot(&cand, t),
                            _ => false,
                        };
                    };
                    (s, ok)
                }
                Op::ArithLL(k, d, a, b) if cand[d as usize] => (
                    d,
                    k != ArithKind::Add || (num_slot(&cand, a) && num_slot(&cand, b)),
                ),
                Op::ArithLK(k, d, a, c) if cand[d as usize] => (
                    d,
                    k != ArithKind::Add
                        || (num_slot(&cand, a)
                            && matches!(chunk.consts[c as usize], Value::Num(_))),
                ),
                _ => continue,
            };
            if !ok {
                cand[dst as usize] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for s in 0..n_slots {
        if cand[s] {
            kinds[s] = Kind::Num;
        }
    }
    (kinds, cand)
}

/// Speculate `Int32` for the `Num` slots that hold an int32 at entry or are initialized from
/// an int32 constant, unless widened.
fn int32_kinds(
    chunk: &Chunk,
    slots: &[Value],
    kinds: &mut [Kind],
    fresh: &[bool],
    widen: &[Widen],
) {
    for s in 0..chunk.n_slots {
        let integer_init = fresh[s] && chunk.ops.iter().enumerate().find_map(|(pc, op)| {
            match *op {
                Op::StoreLocal(dst) if dst as usize == s => Some(pc.checked_sub(1)
                    .is_some_and(|p| matches!(chunk.ops[p], Op::Const(k)
                        if matches!(chunk.consts[k as usize], Value::Num(n) if Kind::int32(n).is_some())))),
                _ => None,
            }
        }).unwrap_or(false);
        if kinds[s] == Kind::Num
            && widen.get(s).copied().unwrap_or_default() == Widen::None
            && ((!fresh[s] && slots.get(s).is_some_and(|v| Kind::Int32.accepts(v))) || integer_init)
        {
            kinds[s] = Kind::Int32;
        }
    }
}

/// The definite-assignment facts and the plan of a region whose slot kinds are decided.
#[allow(clippy::too_many_arguments)]
fn plan_unit(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    this_val: &Value,
    an: &Analysis,
    kinds: &[Kind],
    fresh: &[bool],
    func_mode: bool,
) -> (Defd, Defd, Plan) {
    let defd = Defd::new(chunk, header, backedge, an, fresh, None);
    let tdz_ssa: Vec<bool> = (0..chunk.n_slots)
        .map(|s| an.tdz[s] && kinds[s] != Kind::Boxed)
        .collect();
    let tdzd = Defd::new(chunk, header, backedge, an, &tdz_ssa, Some(func_mode));
    let mut plan = plan(
        interp, env, chunk, header, backedge, slots, an, kinds, &defd, &tdzd,
    );
    call::plan_direct(
        &mut plan, interp, env, chunk, header, backedge, slots, this_val, an, kinds, func_mode,
    );
    // A `get` / `set` / ... site that became a direct JS call is a user method: keep that.
    {
        let (direct, dmethod) = (&plan.direct, &plan.dmethod);
        plan.colm
            .retain(|g, &mut (c, _)| !direct.contains_key(&c) && !dmethod.contains_key(g));
        plan.dvm
            .retain(|g, &mut (c, _)| !direct.contains_key(&c) && !dmethod.contains_key(g));
    }
    (defd, tdzd, plan)
}

/// The IR blocks of the leaders of a region (see [`Leader`]).
fn leader_blocks(fb: &mut FunctionBuilder<'_>, an: &Analysis) -> Vec<Option<Leader>> {
    let mut leaders: Vec<Option<Leader>> = Vec::with_capacity(an.depth.len());
    for i in 0..an.depth.len() {
        leaders.push(if an.leader[i] {
            let depth = an.depth[i].unwrap_or(0);
            Some(Leader {
                block: fb.create_block(),
                depth,
                state: if depth == 0 {
                    Some(Vec::new())
                } else if an.preds[i] > 1 {
                    Some(vec![Entry::Boxed; depth])
                } else {
                    None
                },
                edges: 0,
                visited: false,
                back_left: an.back[i],
                has_back: an.back[i] > 0,
            })
        } else {
            None
        });
    }
    leaders
}

/// The slots of `chunk` that some `Tdz` op puts into their TDZ (see [`Tr::tdz_slots`]).
fn tdz_slot_set(chunk: &Chunk) -> Vec<bool> {
    let mut t = vec![false; chunk.n_slots];
    for op in &chunk.ops {
        if let Op::Tdz(s) = *op {
            if let Some(f) = t.get_mut(s as usize) {
                *f = true;
            }
        }
    }
    t
}

/// Translate a region (see [`build_region`]); `inline`: let direct calls inline their callees.
/// The error says whether any call was inlined.
#[allow(clippy::too_many_arguments)]
fn build_unit(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    an: Analysis,
    kinds: Vec<Kind>,
    fresh: Vec<bool>,
    func_mode: bool,
    this_val: &Value,
    widen: &[Widen],
    inline: bool,
) -> Result<Built, (String, InlineFail)> {
    let n_slots = chunk.n_slots;
    let mut kinds = kinds;
    if chunk.reflect_args && crate::bytecode::reflect::enabled() {
        // A reflective `f.arguments` read (from any call the code makes) sees the parameters'
        // current values in the slots: keep them there.
        for k in kinds.iter_mut().take(chunk.n_params) {
            *k = Kind::Boxed;
        }
    }
    if let Some(base) = chunk.virt_base {
        // A virtual `arguments` / rest object's count and elements are read by index from
        // memory (never written: see `Chunk::virt_base`).
        let s = chunk
            .arguments_slot
            .or(chunk.rest_slot)
            .map_or(0, |s| s as usize);
        for k in (base as usize..chunk.n_params).chain([s]) {
            if let Some(k) = kinds.get_mut(k) {
                *k = Kind::Boxed;
            }
        }
    }
    int32_kinds(chunk, slots, &mut kinds, &fresh, widen);
    let (defd, tdzd, mut plan) = plan_unit(
        interp, env, chunk, header, backedge, slots, this_val, &an, &kinds, &fresh, func_mode,
    );
    let mut an = an;
    let resumes_out = an.resumes.clone();
    let tail_loops = plan.tail_loops.len() as u32;
    an.back[0] += tail_loops;
    an.preds[0] += tail_loops;
    let num_exits;
    let mut pins = std::mem::take(&mut plan.pins);
    let mut boxes = std::mem::take(&mut plan.boxes);
    let mut externs = plan.externs.clone();
    let guarded: Vec<usize> = plan
        .math
        .iter()
        .filter(|(_, s)| s.slot.is_some())
        .map(|(&pc, _)| pc)
        .chain(plan.dname.keys().copied())
        .chain(plan.dmethod.keys().copied())
        .chain(plan.strm.keys().copied())
        .chain(plan.strn.keys().copied())
        .chain(plan.colm.keys().copied())
        .chain(plan.dvm.keys().copied())
        .chain(plan.arrm.keys().copied())
        .collect();
    let self_cell: Box<std::cell::Cell<usize>> = Box::new(std::cell::Cell::new(0));
    let self_entry = &*self_cell as *const std::cell::Cell<usize> as usize;
    boxes.push(self_cell);

    let mut func = Function::new(
        if func_mode {
            format!("{}@{:p}", chunk.debug_name, chunk)
        } else {
            format!("{}@{:p}:loop_{header}_{backedge}", chunk.debug_name, chunk)
        },
        Signature::new(vec![PTR], vec![Type::I64]),
    );
    let hsets;
    let max_stack = {
        let mut fb = FunctionBuilder::new(&mut func);
        let entry = fb.create_entry_block();
        let frame = fb.block_params(entry)[0];
        let slots_p = fb.load(PTR_MEM, frame, FRAME_SLOTS);
        let consts_p = fb.load(PTR_MEM, frame, FRAME_CONSTS);
        let stack_p = fb.load(PTR_MEM, frame, FRAME_STACK);

        let leaders = leader_blocks(&mut fb, &an);
        let (ta_kinds_init, ta_slots_init) =
            ta_slot_info(interp, chunk, header, backedge, slots, func_mode);
        let mut tr = Tr {
            prefetch: interp.jit_prefetch,
            pending_seal: Vec::new(),
            chunk,
            ops: &chunk.ops,
            header,
            backedge,
            fb,
            frame,
            slots: slots_p,
            stackp: stack_p,
            consts: consts_p,
            kinds,
            vars: vec![None; n_slots],
            tdz: vec![None; n_slots],
            undef: vec![None; n_slots],
            fresh,
            defd,
            tdzd,
            func_mode,
            tdz_slots: tdz_slot_set(chunk),
            helpers: vec![None; helpers::ALL.len()],
            stack_helpers: vec![None; helpers::ALL.len()],
            leaders,
            stack: Vec::new(),
            max_stack: 1,
            plan,
            ptr_vars: HashMap::new(),
            arr_vars: HashMap::new(),
            idx_vars: HashMap::new(),
            math_vars: HashMap::new(),
            ta_vars: HashMap::new(),
            ta_len_vars: HashMap::new(),
            dv_vars: HashMap::new(),
            bl_vars: HashMap::new(),
            push_vars: HashMap::new(),
            chain_vars: HashMap::new(),
            ta_kinds: ta_kinds_init,
            ta_slots: ta_slots_init,
            handlers: an.hs.iter().any(|h| !h.is_empty()),
            hs_cur: Vec::new(),
            skip: None,
            pending_append: None,
            chaining: false,
            hsets: Vec::new(),
            err: None,
            self_fn: None,
            self_sizes: Vec::new(),
            self_entry,
            budget: None,
            call_flags: None,
            num_exits: Vec::new(),
            exit_tails: [None, None],
            inl: None,
            ginl: inline_general::Shared::new(interp, chunk, inline, std::mem::take(&mut externs)),
        };
        tr.entry(&an);
        let r = tr.body(&an);
        if let Err(e) = r.and_then(|()| tr.err.take().map_or(Ok(()), Err)) {
            let fail = if !tr.ginl.failed.is_empty() {
                InlineFail::Sites(std::mem::take(&mut tr.ginl.failed))
            } else if tr.ginl.inlined > 0 {
                InlineFail::Unit
            } else {
                InlineFail::None
            };
            return Err((e, fail));
        }
        let Tr {
            fb,
            max_stack,
            kinds: k,
            hsets: h,
            self_sizes,
            num_exits: ne,
            ginl,
            ..
        } = tr;
        num_exits = ne;
        fb.finish();
        kinds = k;
        hsets = h;
        // Direct self-calls reserve this code's own frame size, known only now; so do the
        // frames of inlined bodies.
        let size = frame_bytes(n_slots, max_stack) as i64;
        let patches = self_sizes
            .into_iter()
            .map(|v| (v, size))
            .chain(ginl.sizes.iter().copied());
        for (v, size) in patches {
            if let lumen_codegen::ir::ValueDef::Result(inst, _) = func.values[v.index()].def {
                if let lumen_codegen::ir::InstData::Iconst { imm, .. } =
                    &mut func.insts[inst.index()]
                {
                    *imm = size;
                }
            }
        }
        ginl.finish(&mut pins, &mut boxes, &mut externs);
        mem::classify(&mut func);
        max_stack
    };
    Ok(Built {
        func,
        max_stack,
        kinds,
        hsets,
        pins,
        externs,
        guarded,
        boxes,
        self_entry,
        resumes: resumes_out,
        num_exits,
    })
}

// ---- static analysis ---------------------------------------------------------------------------

/// What the translator needs to know about the region before emitting anything. Vectors indexed
/// by `pc - header` unless noted.
#[derive(Clone)]
struct Analysis {
    /// Operand-stack depth before the op; `None` = unreachable from the header.
    depth: Vec<Option<usize>>,
    /// Starts a basic block.
    leader: Vec<bool>,
    /// Incoming edges of a leader (the entry counts for the header).
    preds: Vec<u32>,
    /// Incoming backward edges of a leader.
    back: Vec<u32>,
    /// Per slot: read or written by a reachable op.
    touched: Vec<bool>,
    /// Per slot: put into its TDZ by a reachable `Tdz`.
    tdz: Vec<bool>,
    /// Region handlers live before the op, `(catch_pc, stack_depth)` outermost first (the
    /// handlers the interpreter had at entry are not included).
    hs: Vec<Vec<(usize, usize)>>,
    /// Function code: the op after each reachable `await` and the stack depth there — entries
    /// of the code (leaders with one more incoming edge, from the entry block).
    resumes: Vec<(usize, usize)>,
}

/// Function mode: for each pc, the `fresh` slots (see [`fn_kinds`]) definitely written before
/// it on every path from the entry — their `undefined` flag is known clear there, so reads need
/// no check. Catch pads know nothing (conservative). Every translated use of a fresh (`Num`)
/// slot either writes it or exits unless it is written, so each such op defines it.
struct Defd {
    /// Bit index of each slot (`usize::MAX` = not fresh).
    idx: Vec<usize>,
    /// Per region pc (offset by `header`), the definitely-written bit set.
    sets: Vec<Vec<u64>>,
    header: usize,
}

impl Defd {
    /// `tdz`: track TDZ flags instead — a `Tdz` op sets the slot's flag, and in function mode
    /// every flag starts clear (slots hold `undefined` at entry).
    fn new(
        chunk: &Chunk,
        header: usize,
        backedge: usize,
        an: &Analysis,
        fresh: &[bool],
        tdz: Option<bool>,
    ) -> Defd {
        let mut idx = vec![usize::MAX; fresh.len()];
        let mut nf = 0;
        for (s, &f) in fresh.iter().enumerate() {
            if f {
                idx[s] = nf;
                nf += 1;
            }
        }
        if nf == 0 {
            return Defd {
                idx,
                sets: Vec::new(),
                header,
            };
        }
        let words = nf.div_ceil(64);
        let n = backedge - header + 1;
        let ops = &chunk.ops;
        let inr = |q: usize| q >= header && q <= backedge && an.depth[q - header].is_some();
        let mut catch = vec![false; n];
        for pc in header..=backedge {
            if let Op::PushHandler(t) = ops[pc] {
                if inr(t as usize) {
                    catch[t as usize - header] = true;
                }
            }
        }
        let mut sets: Vec<Option<Vec<u64>>> = vec![None; n];
        let mut queued = vec![false; n];
        let mut work = vec![header];
        sets[0] = Some(if tdz == Some(true) {
            vec![u64::MAX; words]
        } else {
            vec![0; words]
        });
        queued[0] = true;
        while let Some(pc) = work.pop() {
            queued[pc - header] = false;
            let mut out = sets[pc - header].clone().expect("queued pcs have a set");
            if let (Op::Tdz(sl), Some(_)) = (ops[pc], tdz) {
                let k = idx.get(sl as usize).copied().unwrap_or(usize::MAX);
                if k != usize::MAX {
                    out[k / 64] &= !(1 << (k % 64));
                }
            } else if !matches!(ops[pc], Op::Tdz(_)) {
                for sl in op_slots(&ops[pc]) {
                    let k = idx.get(sl as usize).copied().unwrap_or(usize::MAX);
                    if k != usize::MAX {
                        out[k / 64] |= 1 << (k % 64);
                    }
                }
            }
            let (falls, target) = successors(&ops[pc]);
            let mut succ: Vec<(usize, bool)> = falls
                .then_some(pc + 1)
                .into_iter()
                .chain(target)
                .map(|q| (q, false))
                .collect();
            // A catch pad is entered by throws: it knows nothing.
            if let Op::PushHandler(t) = ops[pc] {
                succ.push((t as usize, true));
            }
            for (q, _) in succ {
                if !inr(q) {
                    continue;
                }
                let r = q - header;
                let changed = if catch[r] {
                    if sets[r].is_none() {
                        sets[r] = Some(vec![0; words]);
                        true
                    } else {
                        false
                    }
                } else {
                    match &mut sets[r] {
                        None => {
                            sets[r] = Some(out.clone());
                            true
                        }
                        Some(cur) => {
                            let mut ch = false;
                            for (c, o) in cur.iter_mut().zip(&out) {
                                let v = *c & *o;
                                ch |= v != *c;
                                *c = v;
                            }
                            ch
                        }
                    }
                };
                if changed && !queued[r] {
                    queued[r] = true;
                    work.push(q);
                }
            }
        }
        Defd {
            idx,
            sets: sets.into_iter().map(|s| s.unwrap_or_default()).collect(),
            header,
        }
    }

    /// Whether fresh slot `s` may still hold its entry `undefined` before the op at `pc`.
    fn maybe_undef(&self, s: usize, pc: usize) -> bool {
        let k = self.idx.get(s).copied().unwrap_or(usize::MAX);
        if k == usize::MAX {
            return false;
        }
        match self.sets.get(pc.wrapping_sub(self.header)) {
            Some(set) if !set.is_empty() => set[k / 64] & (1 << (k % 64)) == 0,
            _ => true,
        }
    }
}

fn analyze(chunk: &Chunk, header: usize, backedge: usize, func: bool) -> Result<Analysis, String> {
    let ops = &chunk.ops;
    if header > backedge || backedge >= ops.len() {
        return Err(format!("bad region {header}..={backedge}"));
    }
    if !func && !matches!(ops[backedge], Op::Jump(t) if t as usize == header) {
        return Err(format!(
            "op at {backedge} is not the backward jump to {header}"
        ));
    }
    let (depth, hs, _) =
        crate::bytecode::verify::stack_region(chunk, header, backedge, func, true)?;
    let inr = |pc: usize| pc >= header && pc <= backedge;
    let n = backedge - header + 1;
    let mut leader = vec![false; n];
    let mut preds = vec![0u32; n];
    let mut back = vec![0u32; n];
    let mut touched = vec![false; chunk.n_slots];
    let mut tdz = vec![false; chunk.n_slots];
    leader[0] = true;
    preds[0] = 1;
    for pc in header..=backedge {
        if depth[pc - header].is_none() {
            continue;
        }
        let op = &ops[pc];
        for s in op_slots(op) {
            let s = s as usize;
            if s >= chunk.n_slots {
                return Err(format!("slot {s} out of range at {pc}"));
            }
            touched[s] = true;
            if matches!(op, Op::Tdz(_)) {
                tdz[s] = true;
            }
        }
        if let Op::PushHandler(t) = *op {
            // A catch pad in the region: entered by throws (any number), always Boxed.
            let t = t as usize;
            if inr(t) {
                if t <= pc {
                    return Err(format!("catch pad {t} before its try at {pc}"));
                }
                leader[t - header] = true;
                preds[t - header] += 2;
            }
        }
        let (falls, target) = successors(op);
        if let Some(t) = target.filter(|&t| inr(t)) {
            leader[t - header] = true;
            preds[t - header] += 1;
            if t <= pc {
                back[t - header] += 1;
            }
        }
        if (target.is_some() || !falls || matches!(op, Op::SwitchLK(..))) && inr(pc + 1) {
            leader[pc + 1 - header] = true;
        }
        if falls && inr(pc + 1) {
            preds[pc + 1 - header] += 1;
        }
    }
    // An async body's code pays an entry and an exit per stretch it runs: only worth it when
    // the stretch from pc 0 to the first `await` has a loop (ops reachable without passing an
    // `await`; see also `resume_on`).
    let awaits = func
        && (header..=backedge)
            .any(|pc| depth[pc - header].is_some() && matches!(ops[pc], Op::Await));
    if awaits {
        let mut seen = vec![false; n];
        let mut work = vec![header];
        let mut looped = false;
        while let Some(pc) = work.pop() {
            if std::mem::replace(&mut seen[pc - header], true) || matches!(ops[pc], Op::Await) {
                continue;
            }
            let (falls, target) = successors(&ops[pc]);
            for q in falls.then_some(pc + 1).into_iter().chain(target) {
                if inr(q) {
                    looped |= q <= pc;
                    work.push(q);
                }
            }
        }
        if !looped {
            return Err("async body without a loop before its first await".into());
        }
    }
    // Resume points: the op after each `await` (no handler is live there, see above).
    let mut resumes = Vec::new();
    if awaits && resume_on() {
        for pc in header..backedge {
            if matches!(ops[pc], Op::Await) {
                if let Some(d) = depth[pc + 1 - header] {
                    leader[pc + 1 - header] = true;
                    preds[pc + 1 - header] += 1;
                    resumes.push((pc + 1, d));
                }
            }
        }
    }
    // `InEnv` runs together with the op after it: nothing may enter between them.
    for pc in header..=backedge {
        if matches!(ops[pc], Op::InEnv(_))
            && depth[pc - header].is_some()
            && (!inr(pc + 1) || leader[pc + 1 - header])
        {
            return Err(format!("InEnv at {pc} split from its op"));
        }
    }
    Ok(Analysis {
        depth,
        leader,
        preds,
        back,
        touched,
        tdz,
        hs,
        resumes,
    })
}

/// Where a borrowed ([`Entry::Ref`]) value lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Src {
    /// A Boxed frame slot: valid until the slot is written.
    Slot(u16),
    /// The binding free name `names[n]` resolves to: valid until JS runs.
    Name(u32),
    /// Captured binding `names[n]` in the activation env: valid until JS runs.
    Cap(u32),
    /// [`Src::Name`] proven mutable (a store target): valid until JS runs.
    NameW(u32),
    /// The global object's data property free name `names[n]` resolves to (a `Property`
    /// address, never a `Ref`): valid until JS runs.
    Glob(u32),
    /// `frame.this_val`: valid for the whole region.
    This,
    /// An object read out of a property without taking a reference, in the stack entry that
    /// holds it (see [`Tr::chain_read`]): valid until anything but its one consumer runs.
    Borrow,
    /// A callee `Value` the code itself keeps alive (a direct call site's resolved callee, see
    /// [`call`]): valid for the code's lifetime.
    Pin,
}

impl Src {
    /// Whether JS running elsewhere can change or move the value.
    fn in_env(self) -> bool {
        matches!(
            self,
            Src::Name(_) | Src::Cap(_) | Src::NameW(_) | Src::Glob(_) | Src::Borrow
        )
    }
}

/// What the translator decides before emitting anything (see [`plan`]).
#[derive(Default)]
struct Plan {
    atomic_calls: HashSet<usize>,
    /// `GetPropLocal` sites seen producing a non-Number at translation (see [`Tr::want_num`]).
    not_num: HashSet<usize>,
    /// `LoadName` sites translated as a borrowed binding address.
    name_ref: HashSet<usize>,
    /// `LoadName` sites read inline from a global object property ([`Src::Glob`]).
    glob_ref: HashSet<usize>,
    /// The `glob_ref` sites whose property held a Number at translation: read as one (any
    /// other value exits).
    glob_num: HashSet<usize>,
    /// `StoreNameCached` sites stored inline: to a binding ([`Src::NameW`]) or a global object
    /// property ([`Src::Glob`]).
    name_store: HashMap<usize, Src>,
    /// Name / capture addresses cached in region variables.
    ptr_srcs: Vec<Src>,
    /// Arrays whose element storage view is tracked (bounds-check elimination).
    arr_srcs: Vec<Src>,
    /// `(array, index slot)` pairs with an in-bounds fact.
    idx_facts: Vec<(Src, u16)>,
    /// Inline call sites (`Math` intrinsics and direct `#[op(fast)]` calls): first pc of the
    /// callee part → the site.
    math: HashMap<usize, Site>,
    /// `Math.f(..)` sites nested in another site's arguments (`Math.floor(Math.sqrt(x))`):
    /// inner site pc -> outer site pc. The outer site's guard also checks the inner one, so
    /// the inner site never exits (the outer placeholders are on the stack).
    nested: HashMap<usize, usize>,
    /// Direct fast calls, by [`Intr::Fast`] index.
    fast: Vec<FastSite>,
    /// Inlined callees, by [`Intr::Inline`] index.
    inl: Vec<inline::InlSite>,
    /// Callees the fast sites' guards compare against.
    pins: Vec<Value>,
    /// Fast entries' addresses (import id `EXT_BASE + index`).
    externs: Vec<u64>,
    /// Direct call sites, by call pc (see [`call`]).
    direct: HashMap<usize, call::DSite>,
    /// Name loads producing a direct site's callee (guarded by identity at the load): load pc
    /// -> call pc.
    dname: HashMap<usize, usize>,
    /// By-name callee producers whose name cache is in global-object mode at plan time: the
    /// global object's box address (pinned in `boxes`), its shape and the entry slot.
    dglobal: HashMap<usize, (usize, u32, u32)>,
    /// `GetMethod`s producing a direct site's callee, validated inline: op pc -> call pc.
    dmethod: HashMap<usize, usize>,
    /// Direct method sites whose body is inlined (see [`inline_this`]), by call pc.
    dthis: HashMap<usize, inline_this::ThisBody>,
    /// The guards of the `Math` calls inside an inlined method body, by call pc (in the order
    /// of the body's `ThisBody::maths`).
    dmath: HashMap<usize, Vec<IntrProbe>>,
    /// Direct sites whose callee only forwards its argument to a `String` static function (see
    /// [`inline_fwd`]), by call pc: the function and the address of the callee environment the
    /// forwarded read was planned under.
    dfwd: HashMap<usize, (StrStatic, usize)>,
    /// What an intrinsic site's guard checks inline (see [`IntrProbe`]), by site pc (the
    /// receiver load; for a folded wrapper, the call pc).
    intr: HashMap<usize, IntrProbe>,
    /// Property reads resolved to an inlined getter, by op pc.
    dget: HashMap<usize, inline_this::Getter>,
    /// Property stores resolved to an inlined setter, by op pc.
    dset: HashMap<usize, inline_this::Getter>,
    /// Property reads and stores resolved to a direct accessor call, by op pc.
    dacc: HashMap<usize, call::AccSite>,
    /// `new` sites built from their constructor's template (see [`new_plan`]), by pc.
    dnew: HashMap<usize, new_plan::NewSite>,
    /// Inline `String.prototype` intrinsic sites (`<string> GetMethod <Number>
    /// CallWithThis(1)`): `GetMethod` pc -> call pc.
    strm: HashMap<usize, usize>,
    /// Fused `String.prototype` method sites (`<string> GetMethod <pure args>
    /// CallWithThis(n)`, see `Tr::strn_begin`): `GetMethod` pc -> (call pc, address of the
    /// site's `Cell<helpers::StrSite>` in `boxes`).
    strn: HashMap<usize, (usize, usize)>,
    /// Fused Map/Set method sites (`<object>.<get|has|set|add>(<pure args>)`, see
    /// `Tr::colm_begin`): `GetMethod` pc -> (call pc, address of the site's `CollSite` cell).
    colm: HashMap<usize, (usize, usize)>,
    /// Fused DataView get/set sites (`<object>.<getUint32|setFloat64|...>(<pure args>)`, see
    /// `Tr::dv_call`): `GetMethod` pc -> (call pc, address of the site's `CollSite` cell for
    /// the generic path).
    dvm: HashMap<usize, (usize, usize)>,
    /// Inline `Array.prototype.push` sites (`<array> GetMethod(push) <value>
    /// CallWithThis(1)`): `GetMethod` pc -> call pc.
    arrm: HashMap<usize, usize>,
    /// Heap cells the direct sites' code embeds addresses of.
    boxes: Vec<Box<dyn std::any::Any>>,
    /// Direct self tail-call sites translated as a jump back to pc 0 (see `Tr::self_tail`),
    /// by call pc: each is a backward edge of the pc 0 leader.
    tail_loops: HashSet<usize>,
}

/// What an inline call site computes.
#[derive(Clone, Copy, Debug)]
enum Intr {
    Math(MathFn),
    /// Index into [`Plan::fast`].
    Fast(usize),
    /// Index into [`Plan::inl`].
    Inline(usize),
    /// `String.fromCharCode(x)` / `String.fromCodePoint(x)`.
    StrStatic(StrStatic),
}

/// An intrinsic site's resolution at plan time, which its guard re-checks inline (no helper call
/// while it holds): the receiver is read through name cache `cache` (of the wrapper's chunk
/// under the wrapper's closure environment for a folded wrapper, else of the running chunk), its
/// ordinary object has shape `shape`, and entry `slot` holds the function object with word
/// `word` (pinned in [`Plan::pins`], so the address cannot be reused).
#[derive(Clone)]
struct IntrProbe {
    cache: u32,
    shape: u32,
    slot: u32,
    word: u64,
    wrapper: Option<(std::rc::Rc<Chunk>, usize)>,
}

fn intr_probe(interp: &Interp, chunk: &Chunk, env: &Env, pc: usize, p: &mut Plan) {
    let Some(&Op::LoadName(_, cache)) = chunk.ops.get(pc) else {
        return;
    };
    if let Some(probe) = intr_resolve(interp, chunk, env, pc, cache, p) {
        p.intr.insert(pc, probe);
    }
}

fn intr_resolve(
    interp: &Interp,
    chunk: &Chunk,
    env: &Env,
    pc: usize,
    cache: u32,
    p: &mut Plan,
) -> Option<IntrProbe> {
    let (shape, slot, f) = helpers::intrinsic_probe(interp, chunk, env, pc)?;
    let Value::Obj(o) = &f else { return None };
    let word = crate::value::PACK_OBJ | crate::value::Gc::word(o) as u64;
    p.pins.push(f);
    Some(IntrProbe {
        cache,
        shape,
        slot,
        word,
        wrapper: None,
    })
}

/// An inline call site: `LoadName GetMethod <args> CallWithThis` (`lfc == false`) or
/// `LoadNameForCall <args> CallWithThis` (`lfc`), the arguments pure unboxed operations, so no
/// placeholder of the callee part is ever materialized.
#[derive(Clone, Copy, Debug)]
struct Site {
    f: Intr,
    /// The `CallWithThis` pc.
    call: usize,
    lfc: bool,
    /// `LoadLocal(slot) <args> Call`: an inlined callee held in a (Boxed) local, guarded at
    /// every call (see [`Helper::SlotGuard`]).
    slot: Option<u16>,
}

/// A direct call of a `#[op(fast)]` entry.
#[derive(Clone, Debug)]
struct FastSite {
    args: Vec<FastArg>,
    ret: FastArg,
    /// The callee's object address (guarded, see [`Helper::FastGuard`]).
    expect: usize,
    /// Index into [`Plan::externs`].
    ext: usize,
}

/// Whether name cache `c` currently resolves through a scope binding (the modes
/// [`Helper::NamePtr`] can return an address for).
fn name_scope_mode(chunk: &Chunk, c: u32) -> bool {
    chunk.name_site_kind(c) == Some(false)
}

fn plan(
    interp: &Interp,
    env: &Env,
    chunk: &Chunk,
    header: usize,
    backedge: usize,
    slots: &[Value],
    an: &Analysis,
    kinds: &[Kind],
    defd: &Defd,
    tdzd: &Defd,
) -> Plan {
    let ops = &chunk.ops;
    let reach = |pc: usize| an.depth[pc - header].is_some();
    let lead = |pc: usize| an.leader[pc - header];
    let num_slot = |s: u16| kinds[s as usize].is_num();
    let is_len = |n: u32| {
        chunk
            .names
            .get(n as usize)
            .is_some_and(|x| &**x == "length")
    };
    let mut p = Plan::default();
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64", target_arch = "arm")) {
        for pc in header + 1..=backedge {
            let Op::GetMethod(name, _) = ops[pc] else {
                continue;
            };
            let argc = match &*chunk.names[name as usize] {
                "add" => 3,
                "compareExchange" => 4,
                _ => continue,
            };
            let Op::LoadName(object, _) = ops[pc - 1] else {
                continue;
            };
            if &*chunk.names[object as usize] != "Atomics" {
                continue;
            }
            let Some(depth) = an.depth[pc - header] else {
                continue;
            };
            for q in pc + 1..=backedge {
                if lead(q) {
                    break;
                }
                if matches!(ops[q], Op::CallWithThis(n) | Op::TailCall(n, true) if n == argc)
                    && an.depth[q - header] == Some(depth + 1 + argc as usize)
                {
                    p.atomic_calls.insert(q);
                    break;
                }
            }
        }
    }
    let add_ptr = |p: &mut Plan, s: Src| {
        if !p.ptr_srcs.contains(&s) {
            p.ptr_srcs.push(s);
        }
    };

    // The arguments of an inline call site: pure unboxed operations in one basic block from
    // `from`, up to the `CallWithThis`. Returns the call pc and the argument kinds (true = Num,
    // false = Bool) when the whole window qualifies.
    // `plain`: the window ends in a `Call` (a callee without receiver) instead.
    // `nest`: the arguments may hold `Math.g(<Number args>)` sites (one level deep), each
    // collected into the third result by its `LoadName` pc.
    let site_args_n =
        |from: usize, plain: bool, nest: bool| -> Option<(usize, Vec<bool>, Vec<usize>)> {
            let mut st: Vec<bool> = Vec::new();
            let mut outer: Option<(Vec<bool>, usize, usize)> = None;
            let mut inner: Vec<usize> = Vec::new();
            let mut q = from;
            while q <= backedge {
                if lead(q) {
                    return None;
                }
                match ops[q] {
                    Op::LoadName(..)
                        if nest && outer.is_none() && q + 1 <= backedge && !lead(q + 1) =>
                    {
                        let Op::GetMethod(m, _) = ops[q + 1] else {
                            return None;
                        };
                        let f = helpers::math_intrinsic(chunk.names.get(m as usize)?)?;
                        if helpers::math_site_failed(chunk, q) {
                            return None;
                        }
                        outer = Some((std::mem::take(&mut st), q, f.arity()));
                        q += 2;
                        continue;
                    }
                    Op::CallWithThis(argc) if outer.is_some() => {
                        let (prev, at, arity) = outer.take().expect("nested site");
                        if argc as usize != st.len() || st.len() != arity || !st.iter().all(|&n| n)
                        {
                            return None;
                        }
                        st = prev;
                        st.push(true);
                        inner.push(at);
                    }
                    Op::CallWithThis(argc) if !plain => {
                        return (argc as usize == st.len()).then_some((q, st, inner));
                    }
                    Op::Call(argc) if plain && outer.is_none() => {
                        return (argc as usize == st.len()).then_some((q, st, inner));
                    }
                    Op::LoadLocal(s)
                        if !tdzd.maybe_undef(s as usize, q)
                            && !defd.maybe_undef(s as usize, q)
                            && kinds[s as usize] != Kind::Boxed =>
                    {
                        st.push(num_slot(s))
                    }
                    Op::Const(k) => match chunk.consts[k as usize] {
                        Value::Num(_) => st.push(true),
                        Value::Bool(_) => st.push(false),
                        _ => return None,
                    },
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                        if st.len() >= 2 && st[st.len() - 1] && st[st.len() - 2] =>
                    {
                        st.pop();
                    }
                    Op::Neg | Op::Plus | Op::BitNot if st.last() == Some(&true) => {}
                    _ => return None,
                }
                q += 1;
            }
            None
        };
    let site_args = |from: usize, plain: bool| -> Option<(usize, Vec<bool>)> {
        site_args_n(from, plain, false).map(|(c, st, _)| (c, st))
    };
    // An inline `Math.f(args)` (`LoadName GetMethod <Number args> CallWithThis(arity)`) or a
    // direct call of a `#[op(fast)]` function resolved from a name (`ns.f(args)` or `f(args)`)
    // whose arguments match its unboxed signature, in one basic block, where nothing between
    // can exit (the receiver/callee entries are placeholders that must never be materialized).
    let site = |p: &mut Plan, pc: usize| -> Option<Site> {
        if helpers::math_site_failed(chunk, pc) {
            return None;
        }
        let lfc = match (ops[pc], ops.get(pc + 1).copied()) {
            (Op::LoadName(..), Some(Op::GetMethod(..))) if pc + 1 <= backedge && !lead(pc + 1) => {
                false
            }
            (Op::LoadNameForCall(..), _) => true,
            _ => return None,
        };
        let (call, args, inner) = site_args_n(pc + if lfc { 1 } else { 2 }, false, true)?;
        if !inner.is_empty() {
            // Nested sites: only for an outer `Math` intrinsic (its guard checks them too).
            let (false, Op::GetMethod(m, _)) = (lfc, ops[pc + 1]) else {
                return None;
            };
            let f = helpers::math_intrinsic(chunk.names.get(m as usize)?)?;
            if args.len() != f.arity() || !args.iter().all(|&n| n) {
                return None;
            }
            for q in inner {
                p.nested.insert(q, pc);
            }
        }
        if let (false, Op::GetMethod(m, _)) = (lfc, ops[pc + 1]) {
            let name = chunk.names.get(m as usize)?;
            if let Some(f) = helpers::math_intrinsic(name) {
                if args.len() != f.arity() || !args.iter().all(|&n| n) {
                    return None;
                }
                intr_probe(interp, chunk, env, pc, p);
                return Some(Site {
                    f: Intr::Math(f),
                    call,
                    lfc,
                    slot: None,
                });
            }
            if let Some(f) = helpers::str_static_intrinsic(name) {
                if helpers::intrinsic_at(interp, chunk, env, pc) {
                    if args.len() != 1 || !args[0] {
                        return None;
                    }
                    intr_probe(interp, chunk, env, pc, p);
                    return Some(Site {
                        f: Intr::StrStatic(f),
                        call,
                        lfc,
                        slot: None,
                    });
                }
            }
        }
        let callee = helpers::site_callee(interp, chunk, env, pc)?;
        let Some((sig_args, ret, addr)) = helpers::fast_sig(interp, &callee) else {
            // A small pure user function: inline its body.
            let (ichunk, shape) = inline::candidate(interp, &callee, &args)?;
            let Value::Obj(o) = &callee else { return None };
            let expect = crate::value::Gc::as_ptr(o) as usize;
            let env_addr = callee_env_addr(&callee).map_or(0, |e| e.0);
            let probes = inline::math_probes(interp, &ichunk, env_addr, &shape.maths, p)?;
            p.pins.push(callee);
            p.inl.push(inline::InlSite {
                chunk: ichunk,
                shape,
                argc: args.len(),
                expect,
                probes,
            });
            return Some(Site {
                f: Intr::Inline(p.inl.len() - 1),
                call,
                lfc,
                slot: None,
            });
        };
        if sig_args.len() != args.len()
            || sig_args.iter().zip(&args).any(|(k, &num)| match k {
                FastArg::F64 | FastArg::I32 | FastArg::U32 => !num,
                FastArg::Bool => num,
                FastArg::Void => true,
            })
        {
            return None;
        }
        let Value::Obj(o) = &callee else { return None };
        let expect = crate::value::Gc::as_ptr(o) as usize;
        let ext = match p.externs.iter().position(|&a| a == addr) {
            Some(k) => k,
            None => {
                p.externs.push(addr);
                p.externs.len() - 1
            }
        };
        p.pins.push(callee);
        p.fast.push(FastSite {
            args: sig_args,
            ret,
            expect,
            ext,
        });
        Some(Site {
            f: Intr::Fast(p.fast.len() - 1),
            call,
            lfc,
            slot: None,
        })
    };

    // `LoadLocal(s) <args> Call(argc)` with a small pure function in Boxed local `s` now: inline
    // it, guarded at every call on the local still holding a function with that body.
    let slot_site = |p: &mut Plan, pc: usize, s: u16| -> Option<Site> {
        let s = s as usize;
        if helpers::math_site_failed(chunk, pc) || kinds.get(s) != Some(&Kind::Boxed) {
            return None;
        }
        let callee = slots.get(s)?;
        if !matches!(callee, Value::Obj(_)) {
            return None;
        }
        let (call, args) = site_args(pc + 1, true)?;
        let (ichunk, shape) = inline::candidate(interp, callee, &args)?;
        // The payload word as stored in the slot (the fast identity check compares it).
        // SAFETY: a `Value` is `VALUE_SIZE` bytes with its payload at `VALUE_PAYLOAD`.
        let expect = unsafe {
            *(callee as *const Value as *const u8)
                .add(VALUE_PAYLOAD as usize)
                .cast::<u64>()
        } as usize;
        let env_addr = callee_env_addr(callee).map_or(0, |e| e.0);
        let probes = inline::math_probes(interp, &ichunk, env_addr, &shape.maths, p)?;
        p.pins.push(callee.clone());
        p.inl.push(inline::InlSite {
            chunk: ichunk,
            shape,
            argc: args.len(),
            expect,
            probes,
        });
        Some(Site {
            f: Intr::Inline(p.inl.len() - 1),
            call,
            lfc: false,
            slot: Some(s as u16),
        })
    };

    for pc in header..=backedge {
        if !reach(pc) {
            continue;
        }
        match ops[pc] {
            Op::LoadLocal(s) => {
                if let Some(m) = slot_site(&mut p, pc, s) {
                    p.math.insert(pc, m);
                }
            }
            Op::LoadNameForCall(..) => {
                if let Some(m) = site(&mut p, pc) {
                    p.math.insert(pc, m);
                }
            }
            Op::LoadName(n, c) => {
                if let Some(m) = site(&mut p, pc) {
                    p.math.insert(pc, m);
                } else if name_scope_mode(chunk, c) {
                    p.name_ref.insert(pc);
                    add_ptr(&mut p, Src::Name(n));
                } else if chunk.name_site_kind(c) == Some(true) {
                    p.glob_ref.insert(pc);
                    add_ptr(&mut p, Src::Glob(n));
                    let num = chunk.name_global_slot(interp, env, c).is_some_and(|s| {
                        interp.global.try_borrow().is_ok_and(|g| {
                            g.props
                                .entry_at(s)
                                .is_some_and(|e| matches!(e.value(), Value::Num(_)))
                        })
                    });
                    if num {
                        p.glob_num.insert(pc);
                    }
                }
            }
            Op::StoreNameCached(n, c) => {
                let src = match chunk.name_site_kind(c) {
                    Some(false) => Src::NameW(n),
                    Some(true) => Src::Glob(n),
                    None => continue,
                };
                p.name_store.insert(pc, src);
                add_ptr(&mut p, src);
            }
            // `++name` on a scope binding: in place through the writable binding pointer.
            Op::UpdateNameCached(n, c, _) if chunk.name_site_kind(c) == Some(false) => {
                p.name_store.insert(pc, Src::NameW(n));
                add_ptr(&mut p, Src::NameW(n));
            }
            Op::LoadCap(n) | Op::UpdateCap(n, _) | Op::StoreCap(n) => {
                add_ptr(&mut p, Src::Cap(n));
            }
            _ => {}
        }
    }

    // A nested site must itself be an inline `Math` site; else its outer site goes too.
    let bad: Vec<usize> = p
        .nested
        .iter()
        .filter(|(q, _)| {
            !p.math
                .get(q)
                .is_some_and(|s| matches!(s.f, Intr::Math(_)) && !s.lfc && s.slot.is_none())
        })
        .map(|(_, &o)| o)
        .collect();
    for o in bad {
        p.math.remove(&o);
        p.nested.retain(|_, v| *v != o);
    }

    // `<string>.charCodeAt(<Number>)`: an inline `String.prototype` intrinsic, its receiver
    // and method guarded at the `GetMethod` (see `Tr::str_begin`).
    for pc in header..=backedge {
        if !reach(pc)
            || helpers::math_site_failed(chunk, pc)
            || p.math.contains_key(&pc.wrapping_sub(1))
        {
            continue;
        }
        let Op::GetMethod(m, c) = ops[pc] else {
            continue;
        };
        if chunk
            .names
            .get(m as usize)
            .and_then(|n| helpers::str_intrinsic(n))
            .is_none()
            || ic_saw_object(interp, chunk, c)
        {
            continue;
        }
        if let Some((call, args)) = site_args(pc + 1, false) {
            if args == [true] {
                p.strm.insert(pc, call);
            }
        }
    }

    // `<string>.<method>(<args>)` for any other native `String.prototype` method, its
    // arguments pure loads: the receiver checked a String at the `GetMethod`, the method read
    // and called by one helper at the call (see `Tr::strn_begin`, `helpers::str_method`).
    for pc in header..=backedge {
        if !reach(pc)
            || p.strm.contains_key(&pc)
            || helpers::math_site_failed(chunk, pc)
            || p.math.contains_key(&pc.wrapping_sub(1))
        {
            continue;
        }
        let Op::GetMethod(m, c) = ops[pc] else {
            continue;
        };
        if !chunk
            .names
            .get(m as usize)
            .is_some_and(|n| helpers::str_native_method(interp, n))
            || ic_saw_object(interp, chunk, c)
        {
            continue;
        }
        // Each argument entry: whether it is known a Number (Number arithmetic runs no JS).
        let mut st: Vec<bool> = Vec::new();
        let mut q = pc + 1;
        let call = loop {
            if q > backedge || lead(q) || st.len() > 4 {
                break None;
            }
            match ops[q] {
                Op::CallWithThis(n) => break (n as usize == st.len()).then_some(q),
                Op::LoadLocal(s)
                    if !tdzd.maybe_undef(s as usize, q) && !defd.maybe_undef(s as usize, q) =>
                {
                    st.push(num_slot(s))
                }
                Op::Const(k) => st.push(matches!(chunk.consts[k as usize], Value::Num(_))),
                Op::Undef => st.push(false),
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                | Op::UShr
                    if st.len() >= 2 && st[st.len() - 1] && st[st.len() - 2] =>
                {
                    st.pop();
                }
                Op::Neg | Op::Plus | Op::BitNot if st.last() == Some(&true) => {}
                _ => break None,
            }
            q += 1;
        };
        if let Some(call) = call {
            let cell: Box<std::cell::Cell<helpers::StrSite>> = Box::default();
            let addr = &*cell as *const std::cell::Cell<helpers::StrSite> as usize;
            p.boxes.push(cell);
            p.strn.insert(pc, (call, addr));
        }
    }

    // `<object>.<getUint32|setFloat64|...>(<args>)` (DataView methods), its arguments pure
    // loads: the receiver checked an object at the `GetMethod`; at the call a DataView reading
    // the intrinsic method accesses its bytes inline (Number arguments), anything else goes
    // through the generic fused call (see `Tr::dv_call`).
    for pc in header..=backedge {
        if !reach(pc)
            || p.strm.contains_key(&pc)
            || p.strn.contains_key(&pc)
            || helpers::math_site_failed(chunk, pc)
            || p.math.contains_key(&pc.wrapping_sub(1))
        {
            continue;
        }
        let Op::GetMethod(m, _) = ops[pc] else {
            continue;
        };
        let Some((_, set)) = chunk
            .names
            .get(m as usize)
            .and_then(|n| crate::builtins::dataview::dv_inline_method(n))
        else {
            continue;
        };
        let mut st: Vec<bool> = Vec::new();
        let mut q = pc + 1;
        let call = loop {
            if q > backedge || lead(q) || st.len() > 3 {
                break None;
            }
            match ops[q] {
                Op::CallWithThis(n) => {
                    let n = n as usize;
                    let ok = n == st.len()
                        && if set {
                            (2..=3).contains(&n)
                        } else {
                            (1..=2).contains(&n)
                        };
                    break ok.then_some(q);
                }
                Op::LoadLocal(s)
                    if !tdzd.maybe_undef(s as usize, q) && !defd.maybe_undef(s as usize, q) =>
                {
                    st.push(num_slot(s))
                }
                Op::Const(k) => st.push(matches!(chunk.consts[k as usize], Value::Num(_))),
                Op::Undef => st.push(false),
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                | Op::UShr
                    if st.len() >= 2 && st[st.len() - 1] && st[st.len() - 2] =>
                {
                    st.pop();
                }
                Op::Neg | Op::Plus | Op::BitNot if st.last() == Some(&true) => {}
                _ => break None,
            }
            q += 1;
        };
        if let Some(call) = call {
            let cell: Box<std::cell::Cell<helpers::CollSite>> = Box::default();
            let addr = &*cell as *const std::cell::Cell<helpers::CollSite> as usize;
            p.boxes.push(cell);
            p.dvm.insert(pc, (call, addr));
        }
    }

    // `<object>.<get|has|set|add>(<args>)` (Map / Set methods), its arguments pure loads: the
    // receiver checked an object at the `GetMethod`, the method read and (for the intrinsic
    // collection methods) run inline by one helper at the call (see `Tr::colm_begin`,
    // `helpers::coll_method`).
    for pc in header..=backedge {
        if !reach(pc)
            || p.strm.contains_key(&pc)
            || p.strn.contains_key(&pc)
            || helpers::math_site_failed(chunk, pc)
            || p.math.contains_key(&pc.wrapping_sub(1))
        {
            continue;
        }
        let Op::GetMethod(m, _) = ops[pc] else {
            continue;
        };
        if !chunk
            .names
            .get(m as usize)
            .is_some_and(|n| crate::builtins::collections::lookup::coll_fast_name(n))
        {
            continue;
        }
        // Each argument entry: whether it is known a Number (Number arithmetic runs no JS).
        let mut st: Vec<bool> = Vec::new();
        let mut q = pc + 1;
        let call = loop {
            if q > backedge || lead(q) || st.len() > 2 {
                break None;
            }
            match ops[q] {
                Op::CallWithThis(n) => break (n as usize == st.len() && n > 0).then_some(q),
                Op::LoadLocal(s)
                    if !tdzd.maybe_undef(s as usize, q) && !defd.maybe_undef(s as usize, q) =>
                {
                    st.push(num_slot(s))
                }
                Op::Const(k) => st.push(matches!(chunk.consts[k as usize], Value::Num(_))),
                Op::Undef => st.push(false),
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                | Op::UShr
                    if st.len() >= 2 && st[st.len() - 1] && st[st.len() - 2] =>
                {
                    st.pop();
                }
                Op::Neg | Op::Plus | Op::BitNot if st.last() == Some(&true) => {}
                _ => break None,
            }
            q += 1;
        };
        if let Some(call) = call {
            let cell: Box<std::cell::Cell<helpers::CollSite>> = Box::default();
            let addr = &*cell as *const std::cell::Cell<helpers::CollSite> as usize;
            p.boxes.push(cell);
            p.colm.insert(pc, (call, addr));
        }
    }

    // `<array>.push(<value>)`: the intrinsic push, receiver and method guarded at the
    // `GetMethod` (see `Tr::arr_begin`); the one argument is a pure value (it runs after the
    // guard, so it can't invalidate it).
    for pc in header..=backedge {
        if !reach(pc)
            || helpers::math_site_failed(chunk, pc)
            || p.math.contains_key(&pc.wrapping_sub(1))
        {
            continue;
        }
        let Op::GetMethod(m, _) = ops[pc] else {
            continue;
        };
        if chunk.names.get(m as usize).map(|n| &**n) != Some("push") {
            continue;
        }
        let call = match site_args(pc + 1, false) {
            Some((call, args)) if args.len() == 1 => Some(call),
            _ if pc + 2 <= backedge
                && !lead(pc + 1)
                && !lead(pc + 2)
                && matches!(ops[pc + 2], Op::CallWithThis(1)) =>
            {
                match ops[pc + 1] {
                    Op::LoadLocal(s)
                        if !tdzd.maybe_undef(s as usize, pc + 1)
                            && !defd.maybe_undef(s as usize, pc + 1) =>
                    {
                        Some(pc + 2)
                    }
                    Op::Const(_) | Op::Undef => Some(pc + 2),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(call) = call {
            p.arrm.insert(pc, call);
        }
    }

    // `i < <a>.length` loop tests: the array source and the index slot.
    for pc in header..=backedge {
        if !reach(pc) || !matches!(ops[pc], Op::JumpIfNotCmp(CmpKind::Lt, _)) {
            continue;
        }
        let fact = if pc >= header + 2
            && !lead(pc)
            && !lead(pc - 1)
            && matches!(ops[pc - 1], Op::GetPropLocal(s, n, _) if is_len(n) && kinds[s as usize] == Kind::Boxed)
            && matches!(ops[pc - 2], Op::LoadLocal(i) if num_slot(i))
        {
            match (ops[pc - 1], ops[pc - 2]) {
                (Op::GetPropLocal(s, ..), Op::LoadLocal(i)) => Some((Src::Slot(s), i)),
                _ => None,
            }
        } else if pc >= header + 3
            && !lead(pc)
            && !lead(pc - 1)
            && !lead(pc - 2)
            && matches!(ops[pc - 1], Op::GetProp(n, _) if is_len(n))
        {
            let src = match ops[pc - 2] {
                Op::LoadLocal(s) if kinds[s as usize] == Kind::Boxed => Some(Src::Slot(s)),
                Op::LoadName(n, _) if p.name_ref.contains(&(pc - 2)) => Some(Src::Name(n)),
                Op::LoadCap(n) => Some(Src::Cap(n)),
                _ => None,
            };
            match (src, ops[pc - 3]) {
                (Some(src), Op::LoadLocal(i)) if num_slot(i) => Some((src, i)),
                _ => None,
            }
        } else {
            None
        };
        // Not for a local holding a typed array (its `length` has its own cache; the Array
        // view would only add loop-carried variables).
        let fact = fact.filter(|&(src, _)| match src {
            Src::Slot(s) => !matches!(slots.get(s as usize), Some(Value::Obj(o))
                if interp.typed_arrays.contains_key(&(crate::value::Gc::as_ptr(o) as usize))),
            _ => true,
        });
        if let Some((src, i)) = fact {
            if !p.idx_facts.contains(&(src, i)) {
                p.idx_facts.push((src, i));
            }
            if !p.arr_srcs.contains(&src) {
                p.arr_srcs.push(src);
            }
        }
    }
    // Element reads of an array held in a local / binding, in a region that never calls out: a
    // tracked element-storage view serves them (see `Tr::elem_read`).
    let calls_out = ops[header..=backedge.min(ops.len() - 1)].iter().any(|op| {
        matches!(
            op,
            Op::Call(_)
                | Op::CallWithThis(_)
                | Op::New(_)
                | Op::CallSpread(_)
                | Op::CallSpreadThis(_)
                | Op::NewSpread(_)
                | Op::ApplyArgs(..)
                | Op::TailCall(..)
                | Op::TailCallSpread(..)
                | Op::SuperCall(_)
                | Op::SuperCallSpread(_)
        )
    });
    if !calls_out {
        for pc in header..=backedge {
            if !reach(pc) || helpers::ta_hot(chunk, pc) {
                continue;
            }
            let src = match ops[pc] {
                Op::GetElemLocal(s) if kinds[s as usize] == Kind::Boxed => Some(Src::Slot(s)),
                Op::GetElem => elem_receiver(chunk, header, pc, &lead, |q| p.name_ref.contains(&q))
                    .filter(|src| match src {
                        Src::Slot(s) => kinds[*s as usize] == Kind::Boxed,
                        _ => true,
                    }),
                _ => None,
            };
            let Some(src) = src else { continue };
            let typed = match src {
                Src::Slot(s) => matches!(slots.get(s as usize), Some(Value::Obj(o))
                    if interp.typed_arrays.contains_key(&(crate::value::Gc::as_ptr(o) as usize))),
                _ => false,
            };
            if !typed && !p.arr_srcs.contains(&src) {
                p.arr_srcs.push(src);
            }
        }
    }
    // `GetPropLocal` sites whose receiver's own data property holds a non-Number now: no Number
    // speculation for their consumer (it would exit, then recompile the whole unit per site).
    for pc in header..=backedge.min(ops.len() - 1) {
        if let Op::GetPropLocal(s, n, _) = ops[pc] {
            if reach(pc)
                && slots
                    .get(s as usize)
                    .zip(chunk.names.get(n as usize))
                    .is_some_and(|(o, name)| {
                        helpers::own_data(interp, o, name)
                            .is_some_and(|v| !matches!(v, Value::Num(_)))
                    })
            {
                p.not_num.insert(pc);
            }
        }
    }
    p
}

// ---- translation -------------------------------------------------------------------------------

/// An abstract operand-stack entry.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Entry {
    /// An unboxed F64.
    Num(V),
    /// An unboxed I32 0/1.
    Bool(V),
    /// An owned `Value` at `frame.stack[depth]`.
    Boxed,
    /// A borrowed value: the address of a `Value` owned elsewhere (see the module docs);
    /// `frame.stack[depth]` holds nothing live.
    Ref(V, Src),
}

/// The IR variables of an array's element-storage view (see [`layout::array_view`]).
#[derive(Clone, Copy)]
struct ArrVars {
    kind: Variable,
    base: Variable,
    count: Variable,
    /// The F64 `length` read next to the view; valid while `kind` is nonzero.
    len: Variable,
}

/// The IR variables of an element site's typed-array view cache ([`Helper::TaView`]): the
/// `Gc` handle word it was taken for, its [`helpers::ta_code`] (0 = none), element 0's address
/// and the length. Reset by [`Tr::invalidate_js`].
#[derive(Clone, Copy)]
struct TaVars {
    obj: Variable,
    kind: Variable,
    data: Variable,
    len: Variable,
}

/// A fused DataView method site's view cache ([`Helper::DvView`]): the `Gc` handle word it was
/// taken for, whether it is set (I32), the view's byte 0 address and byte length, and the
/// [`crate::interpreter::GC_EPOCH`] it was taken in. Reset by [`Tr::invalidate_js`].
#[derive(Clone, Copy)]
struct DvVars {
    obj: Variable,
    ok: Variable,
    data: Variable,
    len: Variable,
    epoch: Variable,
}

/// A `length` read site's typed-array length cache: the `Gc` handle word (0 while unset) and
/// the length. Reset by [`Tr::invalidate_js`].
#[derive(Clone, Copy)]
struct TaLenVars {
    obj: Variable,
    len: Variable,
}

/// An IR block starting a bytecode basic block.
struct Leader {
    block: Block,
    depth: usize,
    /// The abstract stack on entry, once known (see the module docs on merges).
    state: Option<Vec<Entry>>,
    /// Edges emitted so far.
    edges: u32,
    /// The translator reached the block (edges added later would be missed by its seal).
    visited: bool,
    /// Backward edges not yet emitted; the block is sealed when it drops to zero.
    back_left: u32,
    has_back: bool,
}

/// The slow path of an op with an inline fast path.
#[derive(Clone, Copy)]
enum Slow {
    /// Run the op itself through [`Helper::Generic`] (slot-reading ops only on Boxed slots).
    Generic,
    /// A property read through [`Helper::GetProp`] with the result at the op's result index.
    Prop { n: u32, c: u32, obj: PropObj },
}

/// The receiver of a property read's slow path.
#[derive(Clone, Copy)]
enum PropObj {
    /// The entry at this stack index (consumed; an env Ref is materialized first).
    Stack(usize),
    /// A frame slot's address: TDZ-checked (exit before the op), borrowed.
    Slot(V),
    /// An address that stays valid across JS (`this`, a slot Ref), borrowed.
    Ptr(V),
}

/// An operand of a fused local op.
#[derive(Clone, Copy)]
enum Opnd {
    Slot(u16),
    Const(u32),
}

struct Tr<'a, 'f> {
    prefetch: bool,
    /// See [`Built::num_exits`].
    num_exits: Vec<usize>,
    /// The shared ends of exits (see [`Tr::exit_tail`]): `[without, with]` the write-back of
    /// the SSA locals.
    exit_tails: [Option<Block>; 2],
    /// The safepoint budget, kept in a variable (`frame.budget` is read once at entry: only
    /// this code and [`Helper::Safepoint`], which resets it, use it).
    budget: Option<Variable>,
    /// Leaders whose last backward edge was requested by [`Tr::edge`]: sealed by
    /// [`Tr::flush_seals`] once the branch instruction itself exists (sealing earlier would
    /// complete the block's SSA parameters before that edge is a predecessor).
    pending_seal: Vec<Block>,
    chunk: &'a Chunk,
    ops: &'a [Op],
    header: usize,
    backedge: usize,
    fb: FunctionBuilder<'f>,
    frame: V,
    slots: V,
    stackp: V,
    consts: V,
    kinds: Vec<Kind>,
    /// The SSA variable of each `Num` / `Bool` slot.
    vars: Vec<Option<Variable>>,
    /// For SSA slots the region puts into their TDZ: an I32 flag, 1 while the slot is `Empty`.
    tdz: Vec<Option<Variable>>,
    /// For SSA slots that start out `undefined` (function mode, see [`fn_kinds`]): an I32 flag,
    /// 1 until the first write. Reads exit while it is set; write-backs store `undefined`.
    undef: Vec<Option<Variable>>,
    /// The slots with an `undef` flag.
    fresh: Vec<bool>,
    /// Where the fresh slots are definitely assigned (their `undef` flag is known clear).
    defd: Defd,
    /// Where the SSA slots with a TDZ flag are known initialized (the flag is known clear).
    tdzd: Defd,
    /// Whole-function code (see [`build_fn`]) rather than a loop region.
    func_mode: bool,
    /// The slots some `Tdz` op of the chunk puts into their TDZ: no other slot is ever
    /// `Empty`, so its reads need no TDZ check.
    tdz_slots: Vec<bool>,
    helpers: Vec<Option<FuncRef>>,
    /// [`Tr::helpers`] for calls that write only operand-stack `Value`s (see [`Tr::call`]).
    stack_helpers: Vec<Option<FuncRef>>,
    leaders: Vec<Option<Leader>>,
    stack: Vec<Entry>,
    max_stack: usize,
    plan: Plan,
    /// Cached binding addresses (PTR, 0 = unknown), per [`Plan::ptr_srcs`].
    ptr_vars: HashMap<Src, Variable>,
    /// Element-storage views, per [`Plan::arr_srcs`].
    arr_vars: HashMap<Src, ArrVars>,
    /// In-bounds facts (I32), per [`Plan::idx_facts`].
    idx_vars: HashMap<(Src, u16), Variable>,
    /// Passed `Math` guards (I32), per [`Plan::math`] site.
    math_vars: HashMap<usize, Variable>,
    /// Typed-array views, per element-access pc.
    ta_vars: HashMap<usize, TaVars>,
    /// Slots holding a typed array when the region was compiled (see [`Tr::ta_first`]).
    ta_slots: Vec<bool>,
    /// The [`helpers::ta_code`] of the typed array each slot held at compile time (0 = none).
    ta_kinds: Vec<u32>,
    /// Typed-array length caches, per `length` read pc.
    ta_len_vars: HashMap<usize, TaLenVars>,
    /// DataView view caches, per [`Plan::dvm`] call pc.
    dv_vars: HashMap<usize, DvVars>,
    /// `byteLength` read caches (see [`Tr::byte_len_read`]), per read pc: the `Gc` handle
    /// word, the length (F64), whether set, and the collection epoch (the `obj`, `data`, `ok`
    /// and `epoch` of a [`DvVars`]; `len` unused).
    bl_vars: HashMap<usize, (DvVars, Variable)>,
    /// The receiver (payload word, 0 = none) that last passed a push site's guard, per
    /// [`Plan::arrm`] site: the same array needs no re-check until JS runs.
    push_vars: HashMap<usize, Variable>,
    /// The receiver payload (I64, 0 = unset) and the object payload its chained property read
    /// found (I64), per `GetPropLocal` site of a read-only loop (see [`Tr::chain_cached`]).
    chain_vars: HashMap<usize, (Variable, Variable)>,
    /// Whether any op of the region has a live region handler.
    handlers: bool,
    /// Region handlers live at the op being translated (see [`Analysis::hs`]).
    hs_cur: Vec<(usize, usize)>,
    /// The last op a chained read already emitted (see [`Tr::chain_read`]): `body` skips
    /// through it.
    skip: Option<usize>,
    /// The hit path of a fused `c += String.fromCharCode(x)` (see [`Tr::unit_append`]): the pc
    /// where it rejoins the ordinary path, its end block and its stack.
    pending_append: Option<(usize, Option<Block>, Vec<Entry>)>,
    /// A chained read's consumer is being emitted: it does not chain in turn (its own skip
    /// would be lost, and each level would double the code).
    chaining: bool,
    /// Handler sets named by resume exits (`frame.exit_hset - 1`).
    hsets: Vec<Vec<(usize, usize)>>,
    /// A translation failure found while emitting something that cannot return an error.
    err: Option<String>,
    /// The import of this code itself (direct self-calls).
    self_fn: Option<FuncRef>,
    /// Frame-size constants of direct self-calls, patched once `max_stack` is known.
    self_sizes: Vec<V>,
    /// See [`Built::self_entry`].
    self_entry: usize,
    /// The engine's per-activation call flags read at entry, for direct calls (see
    /// [`call`]'s `entry_flags`): `frame.canon`.
    call_flags: Option<V>,
    /// The callee body being translated in place of its call (see [`inline_general`]).
    inl: Option<inline_general::InlCx>,
    /// General-inlining state shared by the unit's own code and every body inlined into it.
    ginl: inline_general::Shared<'a>,
}

/// Declares [`ChunkCtx`]: the fields of [`Tr`] that describe the chunk being translated, which
/// an inlined callee body swaps for its own (see [`inline_general`]).
macro_rules! chunk_ctx {
    ($($f:ident: $t:ty,)*) => {
        /// The per-chunk part of a [`Tr`] (see [`Tr::swap_ctx`]).
        struct ChunkCtx<'a> {
            $($f: $t,)*
        }

        impl<'a> Tr<'a, '_> {
            /// Exchange the translator's per-chunk state with `c`.
            fn swap_ctx(&mut self, c: &mut ChunkCtx<'a>) {
                $(std::mem::swap(&mut self.$f, &mut c.$f);)*
            }
        }
    };
}

chunk_ctx! {
    num_exits: Vec<usize>,
    exit_tails: [Option<Block>; 2],
    chunk: &'a Chunk,
    ops: &'a [Op],
    header: usize,
    backedge: usize,
    frame: V,
    slots: V,
    stackp: V,
    consts: V,
    kinds: Vec<Kind>,
    vars: Vec<Option<Variable>>,
    tdz: Vec<Option<Variable>>,
    undef: Vec<Option<Variable>>,
    fresh: Vec<bool>,
    defd: Defd,
    tdzd: Defd,
    func_mode: bool,
    tdz_slots: Vec<bool>,
    leaders: Vec<Option<Leader>>,
    stack: Vec<Entry>,
    max_stack: usize,
    plan: Plan,
    ptr_vars: HashMap<Src, Variable>,
    arr_vars: HashMap<Src, ArrVars>,
    idx_vars: HashMap<(Src, u16), Variable>,
    math_vars: HashMap<usize, Variable>,
    ta_vars: HashMap<usize, TaVars>,
    ta_slots: Vec<bool>,
    ta_kinds: Vec<u32>,
    ta_len_vars: HashMap<usize, TaLenVars>,
    dv_vars: HashMap<usize, DvVars>,
    bl_vars: HashMap<usize, (DvVars, Variable)>,
    push_vars: HashMap<usize, Variable>,
    chain_vars: HashMap<usize, (Variable, Variable)>,
    handlers: bool,
    hs_cur: Vec<(usize, usize)>,
    skip: Option<usize>,
    pending_append: Option<(usize, Option<Block>, Vec<Entry>)>,
    chaining: bool,
    hsets: Vec<Vec<(usize, usize)>>,
    call_flags: Option<V>,
    inl: Option<inline_general::InlCx>,
}

fn cmp_of(op: &Op) -> Option<CmpKind> {
    Some(match op {
        Op::Lt => CmpKind::Lt,
        Op::Gt => CmpKind::Gt,
        Op::Le => CmpKind::Le,
        Op::Ge => CmpKind::Ge,
        Op::EqEq => CmpKind::EqEq,
        Op::NotEq => CmpKind::NotEq,
        Op::StrictEq => CmpKind::StrictEq,
        Op::StrictNotEq => CmpKind::StrictNotEq,
        _ => return None,
    })
}

fn cmp_op(k: CmpKind) -> Op {
    match k {
        CmpKind::Lt => Op::Lt,
        CmpKind::Gt => Op::Gt,
        CmpKind::Le => Op::Le,
        CmpKind::Ge => Op::Ge,
        CmpKind::EqEq => Op::EqEq,
        CmpKind::NotEq => Op::NotEq,
        CmpKind::StrictEq => Op::StrictEq,
        CmpKind::StrictNotEq => Op::StrictNotEq,
    }
}

fn arith_op(k: ArithKind) -> Op {
    match k {
        ArithKind::Add => Op::Add,
        ArithKind::Sub => Op::Sub,
        ArithKind::Mul => Op::Mul,
        ArithKind::Div => Op::Div,
        ArithKind::Mod => Op::Mod,
        ArithKind::BitAnd => Op::BitAnd,
        ArithKind::BitOr => Op::BitOr,
        ArithKind::BitXor => Op::BitXor,
        ArithKind::Shl => Op::Shl,
        ArithKind::Shr => Op::Shr,
        ArithKind::UShr => Op::UShr,
    }
}

/// IEEE comparison matching `CmpKind::num` (NaN: all false except the inequalities).
fn fcc(k: CmpKind) -> FloatCC {
    match k {
        CmpKind::Lt => FloatCC::Lt,
        CmpKind::Gt => FloatCC::Gt,
        CmpKind::Le => FloatCC::Le,
        CmpKind::Ge => FloatCC::Ge,
        CmpKind::EqEq | CmpKind::StrictEq => FloatCC::Eq,
        CmpKind::NotEq | CmpKind::StrictNotEq => FloatCC::Ne,
    }
}

fn is_eq_kind(k: CmpKind) -> bool {
    matches!(
        k,
        CmpKind::EqEq | CmpKind::NotEq | CmpKind::StrictEq | CmpKind::StrictNotEq
    )
}

fn bin_code(op: &Op) -> Result<u32, String> {
    helpers::binary_op_code(op).ok_or_else(|| format!("no binary code for {op:?}"))
}

impl<'a, 'f> Tr<'a, 'f> {
    // ---- small emitters ----------------------------------------------------------------------

    fn in_region(&self, pc: usize) -> bool {
        pc >= self.header && pc <= self.backedge
    }

    fn is_leader(&self, pc: usize) -> bool {
        self.in_region(pc) && self.leaders[pc - self.header].is_some()
    }

    fn helper(&mut self, h: Helper) -> FuncRef {
        let i = h as usize;
        if let Some(f) = self.helpers[i] {
            return f;
        }
        let f = self.fb.func.import_function_with_effects(
            helpers::signature(h),
            h as u32,
            helpers::effects(h),
        );
        self.helpers[i] = Some(f);
        f
    }

    fn call(&mut self, h: Helper, args: &[V]) -> Option<V> {
        // A frameless inlined body's helpers see its committed call (see `inline_general`),
        // except those that run no JS, cannot throw and read nothing of the frame but its
        // `interp`.
        if let (Some(inline_general::InlCx { fl: Some(fl), .. }), false) = (
            self.inl,
            matches!(
                h,
                Helper::Drop | Helper::Clone | Helper::UnpackClone | Helper::ElemGetStr
            ),
        ) {
            let nf = self.frame;
            self.fl_commit(fl, nf, true);
        }
        let f = if self.writes_stack_only(h, args) {
            self.stack_helper(h)
        } else {
            self.helper(h)
        };
        self.fb.call_fn(f, args).first().copied()
    }

    /// Whether every `Value` the call of `h` with `args` may overwrite or release lies on
    /// this frame's operand stack (the helpers whose effects name the frame slots only for
    /// their pointer arguments).
    fn writes_stack_only(&self, h: Helper, args: &[V]) -> bool {
        let consumed = |c: V, bit: i64| self.iconst_of(c).is_none_or(|c| c & bit != 0);
        match (h, args) {
            (Helper::Drop, &[p]) | (Helper::Clone, &[p, _]) | (Helper::UnpackClone, &[p, _, _]) => {
                self.on_stack(p)
            }
            (Helper::ElemGet, &[_, obj, _, dst, c]) => {
                self.on_stack(dst) && (!consumed(c, !0) || self.on_stack(obj))
            }
            (Helper::ElemGetStr, &[_, obj, key, dst, c]) => {
                self.on_stack(dst)
                    && (!consumed(c, 1) || self.on_stack(obj))
                    && (!consumed(c, 2) || self.on_stack(key))
            }
            _ => false,
        }
    }

    /// Whether `p` is this frame's operand stack pointer plus a constant.
    fn on_stack(&self, p: V) -> bool {
        let f = &*self.fb.func;
        let (p, sp) = (f.resolve(p), f.resolve(self.stackp));
        if p == sp {
            return true;
        }
        match f.values[p.index()].def {
            lumen_codegen::ValueDef::Result(i, 0) => matches!(
                f.inst(i),
                lumen_codegen::ir::InstData::Binary { op: BinaryOp::Iadd, args: [a, b] }
                    if f.resolve(*a) == sp && self.iconst_of(*b).is_some()
            ),
            _ => false,
        }
    }

    fn iconst_of(&self, v: V) -> Option<i64> {
        let f = &*self.fb.func;
        match f.values[f.resolve(v).index()].def {
            lumen_codegen::ValueDef::Result(i, 0) => match f.inst(i) {
                lumen_codegen::ir::InstData::Iconst { imm, .. } => Some(*imm),
                _ => None,
            },
            _ => None,
        }
    }

    /// [`Tr::helper`] with the frame slots left out of its writes.
    fn stack_helper(&mut self, h: Helper) -> FuncRef {
        let i = h as usize;
        if let Some(f) = self.stack_helpers[i] {
            return f;
        }
        let mut e = helpers::effects(h);
        e.writes = e.writes.without(mem::SLOTS);
        let f = self
            .fb
            .func
            .import_function_with_effects(helpers::signature(h), h as u32, e);
        self.stack_helpers[i] = Some(f);
        f
    }

    /// All guards precede the lease. The inlined operation cannot call JS or exit
    /// until the shared backing lock is released, so fallback never repeats an RMW.
    fn atomic_call_begin(&mut self, base: usize, argc: usize) -> Block {
        let slow = self.fb.create_block();
        let done = self.fb.create_block();
        let mut numbers = Vec::new();
        for at in base + 3..base + 2 + argc {
            let tag = self.stack_tag(at);
            let number = self.i32c(TAG_NUM as i64);
            let ok = self.fb.icmp(IntCC::Eq, tag, number);
            self.guard_to(ok, slow);
            numbers.push(self.stack_num(at));
        }
        let mut operands = Vec::new();
        for &n in &numbers[1..] {
            let (v, bad) = self.int32_parts(n);
            let zero = self.i32c(0);
            let ok = self.fb.icmp(IntCC::Eq, bad, zero);
            self.guard_to(ok, slow);
            operands.push(v);
        }
        let callee = self.sptr(base + 1);
        let target = self.sptr(base + 2);
        let count = self.i32c(argc as i64);
        let tagged = self
            .call(
                Helper::AtomicPrepare,
                &[self.frame, callee, target, numbers[0], count],
            )
            .expect("AtomicPrepare returns a pointer");
        let zero = self.ptrc(0);
        let ok = self.fb.icmp(IntCC::Ne, tagged, zero);
        self.guard_to(ok, slow);
        let mask = self.ptrc(-4);
        let pointer = self.fb.binary(BinaryOp::Band, tagged, mask);
        let id = if argc == 3 {
            lumen_codegen::atomics::ADD32
        } else {
            lumen_codegen::atomics::COMPARE_EXCHANGE32
        };
        let function = self
            .fb
            .func
            .import_function(lumen_codegen::atomics::signature(id).unwrap(), id);
        // The intrinsics take the address as I64 on every target.
        let pointer = if PTR == Type::I64 {
            pointer
        } else {
            self.fb.convert(ConvOp::Uext, Type::I64, pointer)
        };
        let mut args = vec![pointer];
        args.extend(operands);
        let old = self.fb.call_fn(function, &args)[0];
        self.call(Helper::AtomicRelease, &[self.frame]);
        let signed = self.fb.convert(ConvOp::FromSint, Type::F64, old);
        let wide = self.fb.convert(ConvOp::Uext, Type::I64, old);
        let unsigned = self.fb.convert(ConvOp::FromSint, Type::F64, wide);
        let one = self.ptrc(1);
        let kind = self.fb.binary(BinaryOp::Band, tagged, one);
        let is_unsigned = self.fb.icmp(IntCC::Ne, kind, zero);
        let result = self.fb.select(is_unsigned, unsigned, signed);
        for at in base..self.stack.len() {
            self.drop_at(at);
        }
        self.store_entry(base, Entry::Num(result));
        self.fb.jump(done, &[]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        done
    }

    fn call_status(&mut self, h: Helper, args: &[V]) -> V {
        self.call(h, args).expect("helper returns a status")
    }

    /// Call a helper that may run JS: every region cache and fact is stale afterwards. Env
    /// Refs must not be live across it (see [`Tr::prepare`]).
    fn call_js(&mut self, h: Helper, args: &[V]) -> V {
        let st = self.call_status(h, args);
        self.invalidate_js();
        st
    }

    /// Reset every region cache and fact (JS may have run).
    fn invalidate_js(&mut self) {
        let vars: Vec<(Variable, Type)> = self
            .ptr_vars
            .values()
            .map(|&v| (v, PTR))
            .chain(self.arr_vars.values().map(|a| (a.kind, Type::I32)))
            .chain(self.idx_vars.values().map(|&v| (v, Type::I32)))
            .chain(self.math_vars.values().map(|&v| (v, Type::I32)))
            .chain(self.ta_vars.values().map(|t| (t.obj, PTR)))
            .chain(self.ta_len_vars.values().map(|t| (t.obj, PTR)))
            .chain(self.dv_vars.values().map(|t| (t.ok, Type::I32)))
            .chain(self.bl_vars.values().map(|t| (t.0.ok, Type::I32)))
            .chain(self.push_vars.values().map(|&v| (v, PTR)))
            .collect();
        self.reset_vars(&vars);
        self.invalidate_chains();
    }

    /// Forget every cached chained-read object (see [`Tr::chain_vars`]).
    fn invalidate_chains(&mut self) {
        if !self.chain_vars.is_empty() {
            let zero = self.i64c(0);
            for &(recv, _) in self.chain_vars.values() {
                self.fb.def_var(recv, zero);
            }
        }
    }

    /// Reset the typed-array view caches: a closure whose `.prototype` is still lazy clears
    /// `ic_plain` too, so a fresh one at a swept typed array's address must not match a cached
    /// handle.
    fn invalidate_ta(&mut self) {
        let vars: Vec<(Variable, Type)> = self
            .ta_vars
            .values()
            .map(|t| (t.obj, PTR))
            .chain(self.ta_len_vars.values().map(|t| (t.obj, PTR)))
            .collect();
        self.reset_vars(&vars);
    }

    /// Reset the element-storage views and in-bounds facts only (an array grew or shrank
    /// natively; no JS ran).
    fn invalidate_elems(&mut self) {
        let vars: Vec<(Variable, Type)> = self
            .arr_vars
            .values()
            .map(|a| (a.kind, Type::I32))
            .chain(self.idx_vars.values().map(|&v| (v, Type::I32)))
            .collect();
        self.reset_vars(&vars);
    }

    fn reset_vars(&mut self, vars: &[(Variable, Type)]) {
        if vars.is_empty() {
            return;
        }
        let z32 = self.i32c(0);
        let zp = self.ptrc(0);
        for &(v, ty) in vars {
            self.fb.def_var(v, if ty == PTR { zp } else { z32 });
        }
    }

    /// Reset the facts about the value at `src` (it is being written).
    fn invalidate_src(&mut self, src: Src) {
        let mut vars = Vec::new();
        if let Some(a) = self.arr_vars.get(&src) {
            vars.push((a.kind, Type::I32));
        }
        for (&(s, i), &v) in &self.idx_vars {
            if s == src || Src::Slot(i) == src {
                vars.push((v, Type::I32));
            }
        }
        self.reset_vars(&vars);
    }

    /// Before writing slot `s`: materialize the Refs to it and drop the facts about it.
    fn slot_write(&mut self, s: usize) {
        for k in 0..self.stack.len() {
            if matches!(self.stack[k], Entry::Ref(_, Src::Slot(x)) if x as usize == s) {
                self.force(k);
            }
        }
        self.invalidate_src(Src::Slot(s as u16));
    }

    /// Materialize a Ref entry at `i` into an owned clone at `frame.stack[i]`.
    fn force(&mut self, i: usize) {
        if let Entry::Ref(p, _) = self.stack[i] {
            let dst = self.sptr(i);
            self.clone_mem(dst, p);
            self.stack[i] = Entry::Boxed;
        }
    }

    /// Make entries `from..` valid `Value`s in memory: unboxed ones get a trivial copy (and
    /// stay unboxed), Refs are materialized (and become Boxed).
    fn box_from(&mut self, from: usize) {
        for i in from..self.stack.len() {
            match self.stack[i] {
                Entry::Ref(..) => self.force(i),
                e => self.store_entry(i, e),
            }
        }
    }

    /// Per-op bookkeeping before translating the op at `pc`: materialize the operands of ops
    /// that cannot read through a Ref, the env Refs that survive an op that may run JS, and
    /// the Refs to a slot the op writes.
    fn prepare(&mut self, pc: usize) {
        let op = self.ops[pc];
        let (pops, _) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
        let d = self.stack.len();
        let pops = pops.min(d);
        let math_part = self.plan.math.contains_key(&pc)
            || self.plan.math.values().any(|s| s.call == pc)
            || self.plan.strm.values().any(|&c| c == pc)
            || self.plan.arrm.values().any(|&c| c == pc)
            || self.site_get_method(pc)
            || self.plan.dname.contains_key(&pc)
            || (self.plan.dmethod.contains_key(&pc)
                && !matches!(self.stack.last(), Some(Entry::Num(_) | Entry::Bool(_))))
            || self.plan.dvm.contains_key(&pc);
        // A direct call reads its operands in place (it runs JS: env Refs below still go).
        // A plain property store writes through a borrowed receiver (see `Tr::ref_receiver`).
        // A fused DataView call reads a borrowed receiver (its slow path boxes the operands
        // before any JS runs).
        let ref_aware = math_part
            || self.plan.dvm.values().any(|&(c, _)| c == pc)
            || self.plan.direct.contains_key(&pc)
            || self.plan.dnew.contains_key(&pc)
            || (matches!(op, Op::AppendProp(..) | Op::SetPropDrop(..) | Op::SetProp(..))
                && !self.plan.dacc.contains_key(&pc)
                && !self.plan.dset.contains_key(&pc))
            || matches!(op, Op::DestructureArr(n) if (1..=8).contains(&n))
            || matches!(
                op,
                Op::Pop
                    | Op::Void
                    | Op::Dup
                    | Op::Dup2
                    | Op::DestructureGuard
                    | Op::GetElem
                    | Op::GetProp(..)
                    | Op::UpdateProp(..)
                    | Op::SetElem
                    | Op::SetElemDrop
                    | Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                    | Op::StoreLocal(_)
                    | Op::GetElemLocal(_)
                    | Op::SetElemLocal(_)
                    | Op::SetElemLocalDrop(_)
                    | Op::Lt
                    | Op::Gt
                    | Op::Le
                    | Op::Ge
                    | Op::EqEq
                    | Op::NotEq
                    | Op::StrictEq
                    | Op::StrictNotEq
                    | Op::JumpIfNotCmp(..)
                    | Op::JumpIfFalse(_)
                    | Op::TypeofIs(..)
            );
        if !ref_aware {
            for k in d - pops..d {
                self.force(k);
            }
        }
        let pure = math_part
            || self.plan.strm.contains_key(&pc)
            || self.plan.strn.contains_key(&pc)
            || self.plan.colm.contains_key(&pc)
            || self.plan.dvm.contains_key(&pc)
            || self.plan.arrm.contains_key(&pc)
            || matches!(
                op,
                Op::Const(_)
                    | Op::Undef
                    | Op::LoadLocal(_)
                    | Op::LoadCap(_)
                    | Op::LoadThis
                    | Op::Dup
                    | Op::Dup2
                    | Op::DestructureGuard
                    | Op::Pop
                    | Op::Void
                    | Op::UpdateLocal(..)
                    | Op::StoreLocal(_)
                    | Op::Tdz(_)
                    | Op::JumpIfFalse(_)
                    | Op::JumpIfFalsePeek(_)
                    | Op::JumpIfTruePeek(_)
                    | Op::JumpIfNotNullishPeek(_)
                    | Op::Not
            )
            || (matches!(op, Op::LoadName(..)) && self.plan.name_ref.contains(&pc))
            || self.num_operands_only(op, d);
        if !pure {
            for k in 0..d - pops {
                if matches!(self.stack[k], Entry::Ref(_, src) if src.in_env()) {
                    self.force(k);
                }
            }
        }
        match op {
            Op::StoreLocal(s) | Op::UpdateLocal(s, _) | Op::Tdz(s) => self.slot_write(s as usize),
            Op::ArithLL(_, s, ..) | Op::ArithLK(_, s, ..) => self.slot_write(s as usize),
            _ => {}
        }
    }

    /// Whether `op` is an arithmetic, bitwise or comparison op whose operands (the top of a
    /// `d` deep stack) are all unboxed: it runs no JS, so borrowed env Refs below survive it.
    fn num_operands_only(&self, op: Op, d: usize) -> bool {
        let unboxed = |n: usize| {
            d >= n
                && self.stack[d - n..d]
                    .iter()
                    .all(|e| matches!(e, Entry::Num(_) | Entry::Bool(_)))
        };
        match op {
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::UShr
            | Op::Lt
            | Op::Gt
            | Op::Le
            | Op::Ge
            | Op::StrictEq
            | Op::StrictNotEq => unboxed(2),
            Op::Neg | Op::Plus | Op::BitNot => unboxed(1),
            _ => false,
        }
    }

    fn i32c(&mut self, v: i64) -> V {
        self.fb.iconst(Type::I32, v)
    }

    fn ptrc(&mut self, v: i64) -> V {
        self.fb.iconst(PTR, v)
    }

    /// Byte offset of `frame.stack[d]` (and account for it in `max_stack`).
    fn soff(&mut self, d: usize) -> i32 {
        self.max_stack = self.max_stack.max(d + 1);
        d as i32 * VALUE_SIZE
    }

    fn sptr(&mut self, d: usize) -> V {
        let off = self.soff(d) as i64;
        let c = self.ptrc(off);
        self.fb.binary(BinaryOp::Iadd, self.stackp, c)
    }

    fn slot_ptr(&mut self, s: usize) -> V {
        let c = self.ptrc(s as i64 * VALUE_SIZE as i64);
        self.fb.binary(BinaryOp::Iadd, self.slots, c)
    }

    fn const_ptr(&mut self, k: usize) -> V {
        let c = self.ptrc(k as i64 * VALUE_SIZE as i64);
        self.fb.binary(BinaryOp::Iadd, self.consts, c)
    }

    fn stack_tag(&mut self, d: usize) -> V {
        let o = self.soff(d);
        self.fb.load(MemKind::I32U8, self.stackp, o)
    }

    fn stack_num(&mut self, d: usize) -> V {
        let o = self.soff(d);
        self.fb.load(MemKind::F64, self.stackp, o + VALUE_PAYLOAD)
    }

    fn stack_bool(&mut self, d: usize) -> V {
        let o = self.soff(d);
        self.fb.load(MemKind::I32U8, self.stackp, o + VALUE_BOOL)
    }

    fn set_stack_tag(&mut self, d: usize, tag: u8) {
        let o = self.soff(d);
        let t = self.i32c(tag as i64);
        self.fb.store(MemKind::I32U8, self.stackp, t, o);
    }

    /// Store an unboxed entry at `frame.stack[d]` (which holds a trivially droppable value).
    fn store_entry(&mut self, d: usize, e: Entry) {
        match e {
            Entry::Num(x) => {
                self.set_stack_tag(d, TAG_NUM);
                let o = self.soff(d);
                self.fb
                    .store(MemKind::F64, self.stackp, x, o + VALUE_PAYLOAD);
            }
            Entry::Bool(b) => {
                self.set_stack_tag(d, TAG_BOOL);
                let o = self.soff(d);
                self.fb
                    .store(MemKind::I32U8, self.stackp, b, o + VALUE_BOOL);
            }
            Entry::Boxed => {}
            // An owned clone (exits and merges, where the entry itself is left behind).
            Entry::Ref(p, _) => {
                let dst = self.sptr(d);
                self.clone_mem(dst, p);
            }
        }
    }

    /// Drop the Boxed value at `frame.stack[d]` (leaving `undefined`): nothing for a trivially
    /// droppable tag, an inline release of an object that stays alive, else a helper call.
    fn drop_at(&mut self, d: usize) {
        let o = self.soff(d);
        let sp = self.stackp;
        self.drop_mem(sp, o);
    }

    /// Take a reference on the object or string at `gc` (its `u32` strong count at `so`); a
    /// saturated count stays put.
    fn retain_inline(&mut self, gc: V, so: i32) {
        let strong = self.fb.load_with(MemKind::I32, gc, so, mem::rc());
        let one = self.i32c(1);
        let s1 = self.fb.binary(BinaryOp::Iadd, strong, one);
        let zero = self.i32c(0);
        let wrapped = self.fb.icmp(IntCC::Eq, s1, zero);
        let kept = self.fb.select(wrapped, strong, s1);
        self.fb.store_with(MemKind::I32, gc, kept, so, mem::rc());
    }

    /// [`Tr::drop_at`] for the `Value` at `base + o` (a frame slot or stack entry).
    fn drop_mem(&mut self, base: V, o: i32) {
        let tag = self.fb.load(MemKind::I32U8, base, o);
        let four = self.i32c(TAG_NUM as i64);
        let big = self.fb.icmp(IntCC::Ugt, tag, four);
        let ref_b = self.fb.create_block();
        let obj_b = self.fb.create_block();
        let dec_b = self.fb.create_block();
        let call_b = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(big, ref_b, &[], cont, &[]);
        self.fb.seal_block(ref_b);
        self.fb.switch_to_block(ref_b);
        let objt = self.i32c(TAG_OBJ as i64);
        let is_obj = self.fb.icmp(IntCC::Eq, tag, objt);
        let rc_so = layout::rc_strong_offset();
        let counted = match rc_so {
            Some(_) => {
                let strt = self.i32c(TAG_STR as i64);
                let is_str = self.fb.icmp(IntCC::Eq, tag, strt);
                self.fb.binary(BinaryOp::Bor, is_obj, is_str)
            }
            None => is_obj,
        };
        self.fb.brif(counted, obj_b, &[], call_b, &[]);
        self.fb.seal_block(obj_b);
        let last_b = self.fb.create_block();
        self.fb.switch_to_block(obj_b);
        let gc = self.fb.load(PTR_MEM, base, o + VALUE_PAYLOAD);
        let so = rc_so.unwrap_or(crate::value::GC_STRONG_OFFSET as i32);
        let strong = self.fb.load_with(MemKind::I32, gc, so, mem::rc());
        // Slow for the last reference (0 / 1) and for a saturated count (`u32::MAX`, which
        // never changes): all three sit at the top of the range after subtracting 2.
        let two = self.i32c(2);
        let s2 = self.fb.binary(BinaryOp::Isub, strong, two);
        let edge = self.i32c(u32::MAX as i64 - 2);
        let last = self.fb.icmp(IntCC::Uge, s2, edge);
        // An object going down to one reference may be half of a function / `.prototype`
        // pair the reference count frees (`Gc`'s drop): the Rust release checks. Branch-free:
        // the word after a string's count (its length) is readable too, and `is_obj` masks it
        // out.
        let zero = self.i32c(0);
        let is2 = self.fb.icmp(IntCC::Eq, s2, zero);
        let w = self.fb.load_with(
            MemKind::I32,
            gc,
            crate::value::GC_WEAK_OFFSET as i32,
            mem::rc(),
        );
        let flag = self.i32c(crate::value::FN_PAIR_FLAG as i64);
        let fl = self.fb.binary(BinaryOp::Band, w, flag);
        let paired = self.fb.icmp(IntCC::Ne, fl, zero);
        let maybe = self.fb.binary(BinaryOp::Band, is2, is_obj);
        let pair = self.fb.binary(BinaryOp::Band, maybe, paired);
        let slow = self.fb.binary(BinaryOp::Bor, last, pair);
        self.fb.brif(slow, last_b, &[], dec_b, &[]);
        self.fb.seal_block(dec_b);
        self.fb.seal_block(last_b);
        self.fb.seal_block(call_b);
        self.fb.switch_to_block(dec_b);
        let one = self.i32c(1);
        let s1 = self.fb.binary(BinaryOp::Isub, strong, one);
        self.fb.store_with(MemKind::I32, gc, s1, so, mem::rc());
        let u = self.i32c(TAG_UNDEFINED as i64);
        self.fb.store(MemKind::I32U8, base, u, o);
        self.fb.jump(cont, &[]);
        for b in [last_b, call_b] {
            self.fb.switch_to_block(b);
            if b == last_b {
                self.fb.mark_cold();
            }
            let oc = self.ptrc(o as i64);
            let p = self.fb.binary(BinaryOp::Iadd, base, oc);
            self.call(Helper::Drop, &[p]);
            self.fb.jump(cont, &[]);
        }
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    fn flush_seals(&mut self) {
        for b in std::mem::take(&mut self.pending_seal) {
            self.fb.seal_block(b);
        }
    }

    /// Continue in a fresh block that `cur` falls into; for fast paths returned by `layout`.
    fn seal_current(&mut self) {
        if let Some(b) = self.fb.current_block() {
            self.fb.seal_block(b);
        }
    }

    // ---- exits -------------------------------------------------------------------------------

    /// Write every SSA local back to its slot, except `skip`.
    fn write_back(&mut self, skip: Option<usize>) {
        for s in 0..self.vars.len() {
            let Some(var) = self.vars[s] else { continue };
            if skip == Some(s) {
                continue;
            }
            let off = s as i32 * VALUE_SIZE;
            let mut v = self.fb.use_var(var);
            if self.kinds[s] == Kind::Int32 {
                v = self.fb.convert(ConvOp::FromSint, Type::F64, v);
            }
            let tag = match self.kinds[s] {
                Kind::Num | Kind::Int32 => {
                    self.fb
                        .store(MemKind::F64, self.slots, v, off + VALUE_PAYLOAD);
                    TAG_NUM
                }
                Kind::Bool => {
                    self.fb
                        .store(MemKind::I32U8, self.slots, v, off + VALUE_BOOL);
                    TAG_BOOL
                }
                Kind::Boxed => continue,
            };
            let mut t = self.i32c(tag as i64);
            if let Some(flag) = self.undef[s] {
                let f = self.fb.use_var(flag);
                let u = self.i32c(TAG_UNDEFINED as i64);
                t = self.fb.select(f, u, t);
            }
            if let Some(flag) = self.tdz[s] {
                let f = self.fb.use_var(flag);
                let e = self.i32c(TAG_EMPTY as i64);
                t = self.fb.select(f, e, t);
            }
            self.fb.store(MemKind::I32U8, self.slots, t, off);
        }
    }

    /// Terminate the current block with an exit: materialize `stack` (entries above it up to
    /// `depth` are already in memory), write back the SSA locals and return the exit word.
    /// `store = Some((slot, d))` moves the Boxed `frame.stack[d]` into SSA slot `slot` instead of
    /// writing that slot back (an op that ran but produced a value of another kind).
    fn emit_exit(
        &mut self,
        pc: usize,
        kind: u64,
        stack: &[Entry],
        depth: usize,
        store: Option<(usize, usize)>,
    ) {
        if kind == EXIT_THROW {
            if let Some(&(catch, hd)) = self.hs_cur.last() {
                self.catch_throw(stack, depth, catch, hd);
                return;
            }
        }
        if kind == EXIT_RESUME && !self.hs_cur.is_empty() {
            let set = self.hs_cur.clone();
            let k = match self.hsets.iter().position(|h| *h == set) {
                Some(k) => k,
                None => {
                    self.hsets.push(set);
                    self.hsets.len() - 1
                }
            };
            let id = self.fb.iconst(Type::I64, k as i64 + 1);
            self.fb.store(MemKind::I64, self.frame, id, FRAME_EXIT_HSET);
        }
        for (i, &e) in stack.iter().enumerate() {
            match e {
                // Exits are cold: a Ref's clone is a helper call, not the inline sequence.
                Entry::Ref(p, _) => {
                    let dst = self.sptr(i);
                    self.call(Helper::Clone, &[dst, p]);
                }
                _ => self.store_entry(i, e),
            }
        }
        // Function code that returns or throws out of the call leaves nothing that reads its
        // slots again (closures capture through the environment).
        let mut wb = !(self.func_mode && kind != EXIT_RESUME);
        if wb && store.is_some() {
            // The moved slot must not be written back: this exit writes back itself.
            self.write_back(store.map(|s| s.0));
            wb = false;
        }
        if let Some((s, d)) = store {
            let p = self.sptr(d);
            let sc = self.i32c(s as i64);
            self.call(Helper::StoreLocal, &[self.frame, sc, p]);
        }
        let dep = self.fb.iconst(Type::I64, depth as i64);
        let w = self.fb.iconst(Type::I64, exit(pc, kind) as i64);
        let tail = self.exit_tail(wb);
        self.fb.jump(tail, &[dep, w]);
    }

    /// The block every exit ends in (`wb`: after writing back the SSA locals): it stores the
    /// operand depth and returns the exit word, both its parameters. One copy per unit instead
    /// of one per exit — a local whose value is the same at every exit needs no parameter at
    /// all (the builder's trivial-parameter removal) — so exits cost their stack stores and a
    /// jump. Sealed when the translation finishes (`FunctionBuilder::finish`).
    fn exit_tail(&mut self, wb: bool) -> Block {
        if let Some(b) = self.exit_tails[wb as usize] {
            return b;
        }
        let tail = self.fb.create_block();
        let dep = self.fb.append_block_param(tail, Type::I64);
        let w = self.fb.append_block_param(tail, Type::I64);
        let cur = self.fb.current_block();
        self.fb.switch_to_block(tail);
        if wb {
            self.write_back(None);
        }
        self.fb
            .store(MemKind::I64, self.frame, dep, FRAME_EXIT_DEPTH);
        match self.inl {
            // An inlined body's frame is finished by the interpreter (see `inline_general`).
            Some(cx) => self.fb.jump(cx.exit, &[w]),
            None => self.fb.ret(&[w]),
        }
        if let Some(c) = cur {
            self.fb.switch_to_block(c);
        }
        self.exit_tails[wb as usize] = Some(tail);
        tail
    }

    /// A throw (the exception in `frame.exception`) under the region handler `(catch, hd)`:
    /// `stack` / `depth` describe the operand stack as for an `EXIT_THROW` exit. Drop the
    /// entries above the handler's depth, move the exception on top and continue at the catch
    /// pad — in the region, or through a resume exit at it.
    fn catch_throw(&mut self, stack: &[Entry], depth: usize, catch: usize, hd: usize) {
        for k in hd..depth.max(stack.len()) {
            if matches!(stack.get(k), Some(Entry::Boxed) | None) {
                self.drop_at(k);
            }
        }
        let dst = self.sptr(hd);
        self.call(Helper::TakeException, &[self.frame, dst]);
        let mut st: Vec<Entry> = (0..hd)
            .map(|k| stack.get(k).copied().unwrap_or(Entry::Boxed))
            .collect();
        st.push(Entry::Boxed);
        let saved_h = self.hs_cur.clone();
        self.hs_cur.pop();
        let mut done = false;
        if self.in_region(catch) {
            match self.leaders[catch - self.header].as_ref() {
                Some(l) if !l.visited => {
                    let saved = std::mem::replace(&mut self.stack, st.clone());
                    match self.edge(false, catch) {
                        Ok(b) => {
                            self.fb.jump(b, &[]);
                            done = true;
                        }
                        Err(e) => {
                            self.err.get_or_insert(e);
                        }
                    }
                    self.stack = saved;
                }
                _ => {
                    self.err
                        .get_or_insert(format!("throw reaches catch pad {catch} after its block"));
                }
            }
        }
        if !done {
            self.emit_exit(catch, EXIT_RESUME, &st, hd + 1, None);
        }
        self.hs_cur = saved_h;
    }

    /// Exit when `cond` is nonzero; continue in a fresh block otherwise.
    fn exit_if(&mut self, cond: V, pc: usize, kind: u64, stack: &[Entry], depth: usize) {
        let ex = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(cond, ex, &[], cont, &[]);
        self.fb.seal_block(ex);
        self.fb.switch_to_block(ex);
        self.fb.mark_cold();
        self.emit_exit(pc, kind, stack, depth, None);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    /// Exit with `EXIT_THROW` at `pc` when a helper status says so.
    fn throw_if(&mut self, status: V, pc: usize, stack: &[Entry], depth: usize) {
        let z = self.i32c(STATUS_OK as i64);
        let c = self.fb.icmp(IntCC::Ne, status, z);
        self.exit_if(c, pc, EXIT_THROW, stack, depth);
    }

    /// Exit before the op at `pc`: the interpreter runs it.
    /// [`Helper::Call`]'s `CALL_AWAIT` flag for a call at `pc` whose result feeds straight into
    /// an `await` (the interpreter's `Call; Await` fusion, see `Interp::note_await_call`).
    pub(super) fn await_fused(&self, pc: usize) -> i64 {
        if matches!(self.ops.get(pc + 1), Some(Op::Await)) {
            helpers::CALL_AWAIT as i64
        } else {
            0
        }
    }

    fn exit_now(&mut self, pc: usize) {
        let st = self.stack.clone();
        self.emit_exit(pc, EXIT_RESUME, &st, st.len(), None);
    }

    /// Exit before the op at `pc` when SSA slot `s` is in its TDZ (the interpreter throws) or
    /// still holds its initial `undefined` (the interpreter reads it).
    fn tdz_guard(&mut self, s: usize, pc: usize) {
        let undef = self.undef[s].filter(|_| self.defd.maybe_undef(s, pc));
        let tdz = self.tdz[s].filter(|_| self.tdzd.maybe_undef(s, pc));
        let f = match (tdz, undef) {
            (Some(a), Some(b)) => {
                let a = self.fb.use_var(a);
                let b = self.fb.use_var(b);
                Some(self.fb.binary(BinaryOp::Bor, a, b))
            }
            (Some(a), None) | (None, Some(a)) => Some(self.fb.use_var(a)),
            (None, None) => None,
        };
        if let Some(f) = f {
            let st = self.stack.clone();
            self.exit_if(f, pc, EXIT_RESUME, &st, st.len());
        }
    }

    fn clear_tdz(&mut self, s: usize) {
        for flag in [self.tdz[s], self.undef[s]].into_iter().flatten() {
            let z = self.i32c(0);
            self.fb.def_var(flag, z);
        }
    }

    // ---- control flow ------------------------------------------------------------------------

    /// Account for an edge from the current state to leader `to` (conforming the stack to the
    /// leader's entry state) and return its block.
    fn edge(&mut self, back: bool, to: usize) -> Result<Block, String> {
        let i = to - self.header;
        let (block, state) = match &self.leaders[i] {
            Some(l) => (l.block, l.state.clone()),
            None => return Err(format!("jump into the middle of a block at {to}")),
        };
        match state {
            Some(st) => {
                if st.len() != self.stack.len() {
                    return Err(format!("stack depth differs at the merge at {to}"));
                }
                for k in 0..st.len() {
                    match (st[k], self.stack[k]) {
                        (Entry::Boxed, Entry::Boxed) => {}
                        (Entry::Boxed, e) => self.store_entry(k, e),
                        (a, b) if a == b => {}
                        _ => return Err(format!("operand kinds differ at the merge at {to}")),
                    }
                }
            }
            None => {
                let st = self.stack.clone();
                self.leaders[i].as_mut().expect("leader").state = Some(st);
            }
        }
        let l = self.leaders[i].as_mut().expect("leader");
        l.edges += 1;
        if back {
            l.back_left = l.back_left.saturating_sub(1);
            if l.back_left == 0 {
                self.pending_seal.push(block);
            }
        }
        Ok(block)
    }

    /// The IR target for a branch from `pc` to `to` with the current stack: a leader, or a fresh
    /// exit block (filled by [`Tr::fill_exit`] after the branch is emitted).
    fn dest(&mut self, pc: usize, to: usize) -> Result<(Block, Option<usize>), String> {
        if self.in_region(to) {
            Ok((self.edge(to <= pc, to)?, None))
        } else {
            Ok((self.fb.create_block(), Some(to)))
        }
    }

    fn fill_exit(&mut self, d: (Block, Option<usize>), stack: &[Entry]) {
        if let (b, Some(to)) = d {
            self.fb.seal_block(b);
            self.fb.switch_to_block(b);
            self.emit_exit(to, EXIT_RESUME, stack, stack.len(), None);
        }
    }

    /// The `SwitchLK` at `pc`: a jump table over the integer cases of the chain behind it, when
    /// the discriminant `s` is a Number local. A discriminant that is no listed integer (a
    /// fraction, NaN, another case kind) continues into the chain, which stays the reference
    /// semantics, so the table only ever skips tests that would fail.
    fn switch_table(&mut self, pc: usize, s: u16) -> Result<(), String> {
        let slot = s as usize;
        if !self.stack.is_empty()
            || !self.kinds[slot].is_num()
            || self.tdz[slot].is_some()
            || self.undef[slot].is_some()
            || pc + 1 > self.backedge
            || !self.is_leader(pc + 1)
        {
            return Ok(());
        }
        let cases = crate::bytecode::switch_table::int_cases(
            &self.chunk.ops,
            pc + 1,
            s,
            &self.chunk.consts,
        );
        let (Some(min), Some(max)) = (
            cases.iter().map(|c| c.0).min(),
            cases.iter().map(|c| c.0).max(),
        ) else {
            return Ok(());
        };
        let span = max as i64 - min as i64 + 1;
        if cases.len() < 4
            || span > 4096
            || span > 8 * cases.len() as i64
            || cases.iter().any(|&(_, body)| body as usize <= pc)
        {
            return Ok(());
        }
        let miss = self.edge(false, pc + 1)?;
        let x = match self.opnd_i32(Opnd::Slot(s), pc) {
            Some(x) => x,
            None => {
                let x = self.opnd_num(Opnd::Slot(s), pc).expect("Number local");
                #[cfg(target_arch = "wasm32")]
                let cv = ConvOp::ToSintSat;
                #[cfg(not(target_arch = "wasm32"))]
                let cv = ConvOp::ToSint;
                let i = self.fb.convert(cv, Type::I32, x);
                let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                let exact = self.fb.fcmp(FloatCC::Eq, back, x);
                let go = self.fb.create_block();
                self.fb.brif(exact, go, &[], miss, &[]);
                self.fb.seal_block(go);
                self.fb.switch_to_block(go);
                i
            }
        };
        let base = self.i32c(min as i64);
        let rel = self.fb.binary(BinaryOp::Isub, x, base);
        let width = self.i32c(span);
        let inb = self.fb.icmp(IntCC::Ult, rel, width);
        let jump = self.fb.create_block();
        self.fb.brif(inb, jump, &[], miss, &[]);
        self.fb.seal_block(jump);
        self.fb.switch_to_block(jump);
        let mut dests: Vec<(u32, (Block, Option<usize>))> = Vec::new();
        let mut targets = Vec::with_capacity(span as usize);
        for k in 0..span {
            let key = (min as i64 + k) as i32;
            let block = match cases.iter().find(|c| c.0 == key) {
                None => miss,
                Some(&(_, body)) => match dests.iter().find(|d| d.0 == body) {
                    Some(d) => d.1 .0,
                    None => {
                        let d = self.dest(pc, body as usize)?;
                        dests.push((body, d));
                        d.0
                    }
                },
            };
            targets.push((block, Vec::new()));
        }
        self.fb.br_table(rel, &targets, (miss, &[]));
        self.flush_seals();
        let st = self.stack.clone();
        for (_, d) in dests {
            self.fill_exit(d, &st);
        }
        Ok(())
    }

    /// Branch on `cond` (nonzero → `then_pc`), both successors taking the current stack.
    fn branch(&mut self, pc: usize, cond: V, then_pc: usize, else_pc: usize) -> Result<(), String> {
        // A Ref materialized for one successor's merge would leak on the other: settle them.
        for k in 0..self.stack.len() {
            self.force(k);
        }
        let st = self.stack.clone();
        let t = self.dest(pc, then_pc)?;
        let e = self.dest(pc, else_pc)?;
        self.fb.brif(cond, t.0, &[], e.0, &[]);
        self.flush_seals();
        self.fill_exit(t, &st);
        self.fill_exit(e, &st);
        Ok(())
    }

    /// The loop safepoint at a backward jump to `to`: count the budget down and, when it runs
    /// out, let the collector / interrupt check run (it may throw).
    fn safepoint(&mut self, to: usize) {
        let bv = self.budget.expect("defined at entry");
        let b = self.fb.use_var(bv);
        let one = self.fb.iconst(Type::I64, 1);
        let b1 = self.fb.binary(BinaryOp::Isub, b, one);
        self.fb.def_var(bv, b1);
        let zero = self.fb.iconst(Type::I64, 0);
        let low = self.fb.icmp(IntCC::Sle, b1, zero);
        let sp = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(low, sp, &[], cont, &[]);
        self.fb.seal_block(sp);
        self.fb.switch_to_block(sp);
        self.fb.mark_cold();
        let st = self.call_js(Helper::Safepoint, &[self.frame]);
        let stack = self.stack.clone();
        self.throw_if(st, to, &stack, stack.len());
        let full = self.fb.iconst(Type::I64, safepoint_budget());
        self.fb.def_var(bv, full);
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    // ---- driver ------------------------------------------------------------------------------

    /// The entry block: guard and load the SSA locals, then enter the header.
    fn entry(&mut self, an: &Analysis) {
        let bv = self.fb.declare_var(Type::I64);
        let b = self.fb.load(MemKind::I64, self.frame, FRAME_BUDGET);
        self.fb.def_var(bv, b);
        self.budget = Some(bv);
        let fail = self.fb.create_block();
        self.declare_ssa(an);
        // Function code with resume points dispatches on `frame.resume`: a resume entry
        // reloads the SSA slots from what the suspended body left (see `resume_slots`).
        let resume = (!an.resumes.is_empty()).then(|| {
            let r = self.fb.load(MemKind::I64, self.frame, FRAME_RESUME);
            let normal = self.fb.create_block();
            let res = self.fb.create_block();
            let join = self.fb.create_block();
            let z = self.i64c(0);
            let is0 = self.fb.icmp(IntCC::Eq, r, z);
            self.fb.brif(is0, normal, &[], res, &[]);
            self.fb.seal_block(normal);
            self.fb.seal_block(res);
            self.fb.switch_to_block(res);
            self.resume_slots(an, fail);
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(normal);
            (r, join)
        });
        for s in 0..self.kinds.len() {
            let tag = match self.kinds[s] {
                Kind::Num | Kind::Int32 => TAG_NUM,
                Kind::Bool => TAG_BOOL,
                Kind::Boxed => continue,
            };
            let var = self.vars[s].expect("declared");
            if let Some(flag) = self.tdz[s] {
                let z = self.i32c(0);
                self.fb.def_var(flag, z);
            }
            if self.fresh[s] && !self.func_mode {
                // Loop code: a Number, or `undefined` (the undef flag set) — anything else fails.
                let off = s as i32 * VALUE_SIZE;
                let t = self.fb.load(MemKind::I32U8, self.slots, off);
                let want = self.i32c(TAG_NUM as i64);
                let is_num = self.fb.icmp(IntCC::Eq, t, want);
                let und = self.i32c(TAG_UNDEFINED as i64);
                let is_und = self.fb.icmp(IntCC::Eq, t, und);
                let ok = self.fb.binary(BinaryOp::Bor, is_num, is_und);
                let next = self.fb.create_block();
                self.fb.brif(ok, next, &[], fail, &[]);
                self.fb.seal_block(next);
                self.fb.switch_to_block(next);
                let p = self.fb.load(MemKind::F64, self.slots, off + VALUE_PAYLOAD);
                let z = self.fb.f64const(0.0);
                let v = self.fb.select(is_num, p, z);
                let v = if self.kinds[s] == Kind::Int32 {
                    let (i, bad) = self.int32_parts(v);
                    let next = self.fb.create_block();
                    self.fb.brif(bad, fail, &[], next, &[]);
                    self.fb.seal_block(next);
                    self.fb.switch_to_block(next);
                    i
                } else {
                    v
                };
                self.fb.def_var(var, v);
                let one = self.i32c(1);
                let zero = self.i32c(0);
                let f = self.fb.select(is_und, one, zero);
                self.fb.def_var(self.undef[s].expect("declared"), f);
                continue;
            }
            if self.fresh[s] {
                // `undefined` at every entry: nothing to load or guard.
                let z = if self.kinds[s] == Kind::Int32 {
                    self.i32c(0)
                } else {
                    self.fb.f64const(0.0)
                };
                self.fb.def_var(var, z);
                let one = self.i32c(1);
                self.fb.def_var(self.undef[s].expect("declared"), one);
                continue;
            }
            let off = s as i32 * VALUE_SIZE;
            let t = self.fb.load(MemKind::I32U8, self.slots, off);
            let want = self.i32c(tag as i64);
            let bad = self.fb.icmp(IntCC::Ne, t, want);
            let next = self.fb.create_block();
            self.fb.brif(bad, fail, &[], next, &[]);
            self.fb.seal_block(next);
            self.fb.switch_to_block(next);
            let v = match self.kinds[s] {
                Kind::Num | Kind::Int32 => {
                    self.fb.load(MemKind::F64, self.slots, off + VALUE_PAYLOAD)
                }
                _ => self.fb.load(MemKind::I32U8, self.slots, off + VALUE_BOOL),
            };
            let v = if self.kinds[s] == Kind::Int32 {
                let (i, bad) = self.int32_parts(v);
                let next = self.fb.create_block();
                self.fb.brif(bad, fail, &[], next, &[]);
                self.fb.seal_block(next);
                self.fb.switch_to_block(next);
                i
            } else {
                v
            };
            self.fb.def_var(var, v);
        }
        if let Some((_, join)) = resume {
            self.fb.jump(join, &[]);
            self.fb.seal_block(join);
            self.fb.switch_to_block(join);
        }
        self.entry_caches(fail);
        let header_block = self
            .edge(false, self.header)
            .expect("the header is a leader");
        if let Some((r, _)) = resume {
            for (k, &(rpc, d)) in an.resumes.iter().enumerate() {
                let go = self.fb.create_block();
                let next = self.fb.create_block();
                let kv = self.i64c(k as i64 + 1);
                let c = self.fb.icmp(IntCC::Eq, r, kv);
                self.fb.brif(c, go, &[], next, &[]);
                self.fb.seal_block(go);
                self.fb.seal_block(next);
                self.fb.switch_to_block(go);
                // The frame's operand stack, moved into the stack area by `enter`.
                self.stack = vec![Entry::Boxed; d];
                self.max_stack = self.max_stack.max(d);
                match self.edge(false, rpc) {
                    Ok(b) => self.fb.jump(b, &[]),
                    Err(e) => {
                        self.err.get_or_insert(e);
                        self.fb.jump(fail, &[]);
                    }
                }
                self.stack.clear();
                self.fb.switch_to_block(next);
            }
        }
        self.fb.jump(header_block, &[]);
        self.fb.seal_block(fail);
        self.fb.switch_to_block(fail);
        let z = self.fb.iconst(Type::I64, 0);
        self.fb.store(MemKind::I64, self.frame, z, FRAME_EXIT_DEPTH);
        let w = self
            .fb
            .iconst(Type::I64, exit(self.header, EXIT_ENTRY_FAIL) as i64);
        self.fb.ret(&[w]);
    }

    /// Declare the IR variables of the SSA slots (and their `undefined` / TDZ flags).
    fn declare_ssa(&mut self, an: &Analysis) {
        for s in 0..self.kinds.len() {
            let ty = match self.kinds[s] {
                Kind::Num => Type::F64,
                Kind::Bool | Kind::Int32 => Type::I32,
                Kind::Boxed => continue,
            };
            self.vars[s] = Some(self.fb.declare_var(ty));
            if self.fresh[s] {
                self.undef[s] = Some(self.fb.declare_var(Type::I32));
            }
            if an.tdz[s] {
                self.tdz[s] = Some(self.fb.declare_var(Type::I32));
            }
        }
    }

    /// The region caches and facts at entry, and the entry-time guards of the plan's `Math`
    /// sites (to `fail` when one does not hold).
    fn entry_caches(&mut self, fail: Block) {
        // Region caches start unknown; `Math` guards are checked here, so a replaced intrinsic
        // fails the entry (and after enough failures the loop recompiles without the site).
        let zp = self.ptrc(0);
        let z32 = self.i32c(0);
        for &src in &self.plan.ptr_srcs.clone() {
            let v = self.fb.declare_var(PTR);
            self.fb.def_var(v, zp);
            self.ptr_vars.insert(src, v);
        }
        for &src in &self.plan.arr_srcs.clone() {
            let a = ArrVars {
                kind: self.fb.declare_var(Type::I32),
                base: self.fb.declare_var(PTR),
                count: self.fb.declare_var(PTR),
                len: self.fb.declare_var(Type::F64),
            };
            self.fb.def_var(a.kind, z32);
            self.fb.def_var(a.base, zp);
            self.fb.def_var(a.count, zp);
            let zf = self.fb.f64const(0.0);
            self.fb.def_var(a.len, zf);
            self.arr_vars.insert(src, a);
        }
        // Typed-array caches only where the slots showed typed arrays at compile time (each is
        // a few loop-carried variables); other sites take a fresh view per access.
        let any_ta = self.ta_slots.iter().any(|&b| b);
        let ta_slot = |s: u16| self.ta_slots.get(s as usize).copied().unwrap_or(false);
        let mut elem_sites = Vec::new();
        let mut len_sites = Vec::new();
        for pc in self.header..=self.backedge {
            let op = self.ops[pc];
            let (elem, local) = match op {
                Op::GetElem | Op::SetElem | Op::SetElemDrop => (true, None),
                Op::GetElemLocal(s) | Op::SetElemLocal(s) | Op::SetElemLocalDrop(s) => {
                    (true, Some(s))
                }
                Op::GetProp(..) | Op::GetPropThis(..) => (false, None),
                Op::GetPropLocal(s, ..) => (false, Some(s)),
                _ => continue,
            };
            // Element sites on a local keep a view cache even when the slot held no typed
            // array at compile time: a region compiled for Arrays and later fed typed arrays
            // (one function serving both) would otherwise take a fresh view per access.
            if !local.map_or(any_ta, ta_slot) && !helpers::ta_hot(self.chunk, pc) {
                continue;
            }
            if elem {
                elem_sites.push(pc);
            } else if let Op::GetProp(n, _) | Op::GetPropThis(n, _) | Op::GetPropLocal(_, n, _) = op
            {
                if self
                    .chunk
                    .names
                    .get(n as usize)
                    .is_some_and(|x| &**x == "length")
                {
                    len_sites.push(pc);
                }
            }
        }
        for pc in elem_sites {
            {
                let t = TaVars {
                    obj: self.fb.declare_var(PTR),
                    kind: self.fb.declare_var(Type::I32),
                    data: self.fb.declare_var(PTR),
                    len: self.fb.declare_var(PTR),
                };
                for (v, z) in [(t.obj, zp), (t.kind, z32), (t.data, zp), (t.len, zp)] {
                    self.fb.def_var(v, z);
                }
                self.ta_vars.insert(pc, t);
            }
        }
        for pc in len_sites {
            let t = TaLenVars {
                obj: self.fb.declare_var(PTR),
                len: self.fb.declare_var(Type::F64),
            };
            let zf = self.fb.f64const(0.0);
            self.fb.def_var(t.obj, zp);
            self.fb.def_var(t.len, zf);
            self.ta_len_vars.insert(pc, t);
        }
        for &key in &self.plan.idx_facts.clone() {
            let v = self.fb.declare_var(Type::I32);
            self.fb.def_var(v, z32);
            self.idx_vars.insert(key, v);
        }
        // (Local-callee sites check at every call instead: the local may change.)
        let mut sites: Vec<usize> = self
            .plan
            .math
            .iter()
            .filter(|(_, s)| s.slot.is_none())
            .map(|(&pc, _)| pc)
            .collect();
        sites.sort_unstable();
        for pc in sites {
            let ok = self.site_guard(pc);
            let zero = self.i32c(0);
            let bad = self.fb.icmp(IntCC::Eq, ok, zero);
            let next = self.fb.create_block();
            self.fb.brif(bad, fail, &[], next, &[]);
            self.fb.seal_block(next);
            self.fb.switch_to_block(next);
            let v = self.fb.declare_var(Type::I32);
            let one = self.i32c(1);
            self.fb.def_var(v, one);
            self.math_vars.insert(pc, v);
        }
        let mut dvs: Vec<usize> = self.plan.dvm.values().map(|&(c, _)| c).collect();
        dvs.sort_unstable();
        for pc in dvs {
            let t = DvVars {
                obj: self.fb.declare_var(PTR),
                ok: self.fb.declare_var(Type::I32),
                data: self.fb.declare_var(PTR),
                len: self.fb.declare_var(PTR),
                epoch: self.fb.declare_var(Type::I32),
            };
            let (zp, z32) = (self.ptrc(0), self.i32c(0));
            for (v, z) in [
                (t.obj, zp),
                (t.ok, z32),
                (t.data, zp),
                (t.len, zp),
                (t.epoch, z32),
            ] {
                self.fb.def_var(v, z);
            }
            self.dv_vars.insert(pc, t);
        }
        for pc in self.header..=self.backedge {
            let n = match self.ops[pc] {
                Op::GetProp(n, _) | Op::GetPropThis(n, _) | Op::GetPropLocal(_, n, _) => n,
                _ => continue,
            };
            if self
                .chunk
                .names
                .get(n as usize)
                .is_none_or(|x| &**x != "byteLength")
            {
                continue;
            }
            let t = DvVars {
                obj: self.fb.declare_var(PTR),
                ok: self.fb.declare_var(Type::I32),
                data: self.fb.declare_var(PTR),
                len: self.fb.declare_var(PTR),
                epoch: self.fb.declare_var(Type::I32),
            };
            let lv = self.fb.declare_var(Type::F64);
            let (zp, z32, zf) = (self.ptrc(0), self.i32c(0), self.fb.f64const(0.0));
            for (v, z) in [(t.obj, zp), (t.ok, z32), (t.epoch, z32)] {
                self.fb.def_var(v, z);
            }
            self.fb.def_var(lv, zf);
            self.bl_vars.insert(pc, (t, lv));
        }
        let mut pushes: Vec<usize> = self.plan.arrm.keys().copied().collect();
        pushes.sort_unstable();
        for pc in pushes {
            let v = self.fb.declare_var(PTR);
            let zp = self.ptrc(0);
            self.fb.def_var(v, zp);
            self.push_vars.insert(pc, v);
        }
        if !self.func_mode {
            for pc in self.header..=self.backedge {
                let Op::GetPropLocal(sl, n, c) = self.ops[pc] else {
                    continue;
                };
                if self.chains(pc, n, c).is_none()
                    || matches!(&*self.chunk.names[n as usize], "NaN" | "Infinity")
                    || !self.chain_cached(sl)
                {
                    continue;
                }
                let (recv, obj) = (
                    self.fb.declare_var(Type::I64),
                    self.fb.declare_var(Type::I64),
                );
                let zero = self.i64c(0);
                self.fb.def_var(recv, zero);
                self.fb.def_var(obj, zero);
                self.chain_vars.insert(pc, (recv, obj));
            }
        }
        // String intrinsic sites check at the site (the guard needs the receiver); so do the
        // folded wrapper calls (the guard needs the callee's cell).
        let mut strs: Vec<usize> = self
            .plan
            .strm
            .keys()
            .chain(self.plan.dfwd.keys())
            .chain(self.plan.dmath.keys())
            .copied()
            .chain(self.plan.math.iter().filter_map(|(&pc, s)| match s.f {
                Intr::Inline(k) if s.slot.is_some() && !self.plan.inl[k].probes.is_empty() => {
                    Some(pc)
                }
                _ => None,
            }))
            .collect();
        strs.sort_unstable();
        strs.dedup();
        for pc in strs {
            let v = self.fb.declare_var(Type::I32);
            let zero = self.i32c(0);
            self.fb.def_var(v, zero);
            self.math_vars.insert(pc, v);
        }
        if self.plan.direct.values().any(|s| !s.construct) || !self.plan.dacc.is_empty() {
            self.call_flags = self.entry_flags();
        }
    }

    /// The SSA slots at a resume entry (after an `await`): each holds a value of its kind, or
    /// — a fresh local still unassigned — `undefined`, or — one in its TDZ — `Empty`; anything
    /// else fails the entry (the interpreter continues).
    fn resume_slots(&mut self, an: &Analysis, fail: Block) {
        for s in 0..self.kinds.len() {
            let (num, tag) = match self.kinds[s] {
                Kind::Num | Kind::Int32 => (true, TAG_NUM),
                Kind::Bool => (false, TAG_BOOL),
                Kind::Boxed => continue,
            };
            let off = s as i32 * VALUE_SIZE;
            let t = self.fb.load(MemKind::I32U8, self.slots, off);
            let want = self.i32c(tag as i64);
            let mut ok = self.fb.icmp(IntCC::Eq, t, want);
            let und = self.i32c(TAG_UNDEFINED as i64);
            let is_undef = self.fb.icmp(IntCC::Eq, t, und);
            let emp = self.i32c(TAG_EMPTY as i64);
            let is_empty = self.fb.icmp(IntCC::Eq, t, emp);
            if self.fresh[s] {
                ok = self.fb.binary(BinaryOp::Bor, ok, is_undef);
            }
            if an.tdz[s] {
                ok = self.fb.binary(BinaryOp::Bor, ok, is_empty);
            }
            let next = self.fb.create_block();
            self.fb.brif(ok, next, &[], fail, &[]);
            self.fb.seal_block(next);
            self.fb.switch_to_block(next);
            let v = if num {
                self.fb.load(MemKind::F64, self.slots, off + VALUE_PAYLOAD)
            } else {
                self.fb.load(MemKind::I32U8, self.slots, off + VALUE_BOOL)
            };
            let v = if self.kinds[s] == Kind::Int32 {
                // An Empty payload is unspecified; its value is hidden until the TDZ clears.
                let z = self.fb.f64const(0.0);
                let unset = self.fb.binary(BinaryOp::Bor, is_empty, is_undef);
                let v = self.fb.select(unset, z, v);
                let (i, bad) = self.int32_parts(v);
                let next = self.fb.create_block();
                self.fb.brif(bad, fail, &[], next, &[]);
                self.fb.seal_block(next);
                self.fb.switch_to_block(next);
                i
            } else {
                v
            };
            self.fb.def_var(self.vars[s].expect("declared"), v);
            if let Some(f) = self.undef[s] {
                self.fb.def_var(f, is_undef);
            }
            if let Some(f) = self.tdz[s] {
                self.fb.def_var(f, is_empty);
            }
        }
    }

    /// The template of the `MakeObject(start, n, tidx)` literal when it instantiates in one
    /// box ([`Props::fast_template`](crate::value::Props::fast_template)): its address (the
    /// chunk keeps it). Initialized here as the interpreter's first run would
    /// (`Interp::make_plain_object_templated`): template keys are distinct.
    fn lit_template(&self, start: u32, n: usize, tidx: u32) -> Option<usize> {
        let cell = self.chunk.obj_maps.get(tidx as usize)?;
        let keys = self.chunk.names.get(start as usize..start as usize + n)?;
        let map = cell.get_or_init(|| {
            let mut p = crate::value::Props::new();
            for k in keys {
                p.insert(k.clone(), crate::value::Property::plain(Value::Undefined));
            }
            p
        });
        map.fast_template(crate::value::INLINE_PROPS_WIDE)
            .then_some(map as *const crate::value::Props as usize)
    }

    fn body(&mut self, an: &Analysis) -> Result<(), String> {
        let mut dead = false;
        for pc in self.header..=self.backedge {
            let i = pc - self.header;
            if self.leaders[i].is_some() {
                if !dead && !self.fb.is_filled() {
                    let b = self.edge(false, pc)?;
                    self.fb.jump(b, &[]);
                    self.flush_seals();
                }
                let l = self.leaders[i].as_mut().expect("leader");
                l.visited = true;
                if l.edges == 0 && !l.has_back {
                    // No edge reached it (its predecessors all exited): dead code.
                    dead = true;
                    continue;
                }
                dead = false;
                let (block, has_back) = (l.block, l.has_back);
                let depth = l.depth;
                let st = l
                    .state
                    .get_or_insert_with(|| vec![Entry::Boxed; depth])
                    .clone();
                self.fb.switch_to_block(block);
                if !has_back {
                    self.fb.seal_block(block);
                }
                self.stack = st;
            }
            if self.pending_append.as_ref().is_some_and(|p| p.0 == pc) {
                let (_, hit, st) = self.pending_append.take().expect("checked");
                let plain = (self.fb.current_block(), self.stack.clone());
                self.merge_paths(vec![(hit, st), plain])?;
                if let Some(Op::ArithLL(_, d, ..)) = self.ops.get(pc - 1) {
                    self.invalidate_src(Src::Slot(*d));
                }
            }
            if let Some(last) = self.skip.filter(|&last| pc <= last) {
                if pc == last {
                    self.skip = None;
                }
                continue;
            }
            if dead || self.fb.is_filled() || an.depth[i].is_none() {
                continue;
            }
            debug_assert_eq!(
                Some(self.stack.len()),
                an.depth[i],
                "abstract depth at {pc}"
            );
            self.hs_cur.clone_from(&an.hs[i]);
            if self.stack.is_empty() {
                self.vector_prefix(pc);
            }
            self.op(pc)?;
        }
        if self.pending_append.is_some() {
            return Err("unjoined string append fusion".into());
        }
        Ok(())
    }

    // ---- speculation -------------------------------------------------------------------------

    /// Whether the value the op at `pc` leaves at stack index `at` is consumed by an op that
    /// wants a Number (so the producer speculates Num and exits after itself on anything else),
    /// looking ahead within the basic block.
    fn want_num(&self, pc: usize, at: usize) -> bool {
        // The site kept producing non-Numbers (see `helpers::note_num_exit`).
        if helpers::no_num(self.chunk, pc) || self.plan.not_num.contains(&pc) {
            return false;
        }
        // A typed-array read yields a Number unless out of range or of a BigInt kind (exits).
        let ta_read = match self.ops[pc] {
            Op::GetElemLocal(s) => {
                self.ta_slots.get(s as usize).copied().unwrap_or(false)
                    || helpers::ta_hot(self.chunk, pc)
            }
            Op::GetElem => helpers::ta_hot(self.chunk, pc),
            _ => false,
        };
        let mut depth = at + 1;
        let mut q = pc + 1;
        while q <= self.backedge && !self.is_leader(q) {
            let Some((pops, pushes)) = self.chunk.jit_stack_effect(q) else {
                return false;
            };
            let Some(below) = depth.checked_sub(pops) else {
                return false;
            };
            if below <= at {
                let pos = at - below;
                return match self.ops[q] {
                    Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                    | Op::Neg
                    | Op::BitNot
                    | Op::Lt
                    | Op::Gt
                    | Op::Le
                    | Op::Ge => true,
                    Op::JumpIfNotCmp(k, _) => !is_eq_kind(k),
                    Op::StoreLocal(s) => self.kinds[s as usize].is_num(),
                    // An element key (`tbl[bytes[i]]`).
                    Op::GetElemLocal(_) | Op::SetElemLocal(_) | Op::SetElemLocalDrop(_) => {
                        ta_read && pos == 0
                    }
                    Op::GetElem | Op::SetElem | Op::SetElemDrop => ta_read && pos == 1,
                    Op::Call(n) | Op::TailCall(n, false) => {
                        pos >= 1 && self.direct_arg_num(q, pos - 1, n as usize)
                    }
                    Op::CallWithThis(n) | Op::TailCall(n, true) => {
                        pos >= 2 && self.direct_arg_num(q, pos - 2, n as usize)
                    }
                    // `+` concatenates strings: only speculate when the other side is a Number.
                    Op::Add => {
                        (pos == 1
                            && q == pc + 1
                            && at >= 1
                            && matches!(self.stack.get(at - 1), Some(Entry::Num(_))))
                            || (pos == 0
                                && q == pc + 2
                                && match self.ops[pc + 1] {
                                    Op::LoadLocal(s) => self.kinds[s as usize].is_num(),
                                    Op::Const(k) => {
                                        matches!(self.chunk.consts[k as usize], Value::Num(_))
                                    }
                                    _ => false,
                                })
                    }
                    _ => false,
                };
            }
            depth = below + pushes;
            q += 1;
        }
        false
    }

    /// Whether argument `k` (of `argc`) of the direct site at `q` binds a parameter its callee's
    /// function code keeps as a Number (an unboxed argument then needs no boxing; one that is
    /// not a Number exits after the producing op).
    fn direct_arg_num(&self, q: usize, k: usize, argc: usize) -> bool {
        let Some(site) = self.plan.direct.get(&q) else {
            return false;
        };
        if k >= argc || k >= site.n_params || site.word == 0 || site.adaptor != call::Adaptor::None
        {
            return false;
        }
        // SAFETY: the plan pins the site's callee, which keeps its chunk alive.
        let cc = unsafe { &*(site.chunk as *const Chunk) };
        let Ok(fs) = cc.jit.func.try_borrow() else {
            return false;
        };
        fs.widen.get(k).is_none_or(|w| *w == Widen::None)
            && fs
                .code
                .as_ref()
                .is_some_and(|c| matches!(c.kinds.get(k), Some(Kind::Num | Kind::Int32)))
    }

    // ---- generic paths -----------------------------------------------------------------------

    /// Call [`Helper::Generic`] on `run` over `frame.stack[base..depth]` (valid Boxed values in
    /// memory); a throw exits at `pc` with the entries below `base` materialized and all
    /// `depth` entries (the helper wrote back what the op left).
    fn call_generic(&mut self, run: usize, base: usize, depth: usize, pc: usize) {
        let (pops, pushes) = self.chunk.jit_stack_effect(run).unwrap_or((0, 0));
        self.max_stack = self
            .max_stack
            .max(depth)
            .max(depth.saturating_sub(pops) + pushes);
        let r = self.i32c(run as i64);
        let bv = self.i32c(base as i64);
        let dv = self.i32c(depth as i64);
        let st = self.call_js(Helper::Generic, &[self.frame, r, bv, dv]);
        let below = self.stack[..base.min(self.stack.len())].to_vec();
        self.throw_if(st, pc, &below, depth);
    }

    /// Continue in a fresh block marked cold: code from a site that never ran so far.
    fn cold_from_here(&mut self) {
        if self.fb.current_block().is_none() || self.fb.is_filled() {
            return;
        }
        let b = self.fb.create_block();
        self.fb.jump(b, &[]);
        self.fb.seal_block(b);
        self.fb.switch_to_block(b);
        self.fb.mark_cold();
    }

    /// Run the op at `pc` through [`Helper::Generic`].
    fn generic(&mut self, pc: usize) {
        let (pops, pushes) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
        let d = self.stack.len();
        self.box_from(d - pops);
        self.call_generic(pc, d - pops, d, pc);
        self.stack.truncate(d - pops);
        self.stack.extend(std::iter::repeat_n(Entry::Boxed, pushes));
    }

    /// Emit `slow` for the op at `pc` from the current (pre-op) stack. Returns false when it
    /// exited; otherwise the stack is the op's post state with Boxed results.
    fn slow_path(&mut self, pc: usize, slow: Slow) -> bool {
        self.fb.mark_cold();
        let (pops, pushes) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
        let d = self.stack.len();
        match slow {
            Slow::Generic => {
                self.generic(pc);
                return true;
            }
            Slow::Prop { n, c, obj } => {
                // The result is the op's last push (`GetMethod` keeps its receiver below it).
                let at = d - pops + pushes - 1;
                // A borrowed receiver at `at` is overwritten by the result, not cloned first:
                // the helper stores into `at` without dropping what is there.
                if matches!(obj, PropObj::Stack(_)) {
                    self.box_from(at);
                }
                let (objp, consume) = match obj {
                    PropObj::Stack(i) => {
                        self.force(i);
                        (self.sptr(i), 1)
                    }
                    PropObj::Slot(p) => {
                        self.slot_tdz_exit(p, pc);
                        (p, 0)
                    }
                    PropObj::Ptr(p) => (p, 0),
                };
                let (nv, cv, kv) = (self.i32c(n as i64), self.i32c(c as i64), self.i32c(consume));
                let dst = self.sptr(at);
                let st = self.call_js(Helper::GetProp, &[self.frame, nv, cv, objp, kv, dst]);
                let below = self.stack[..at].to_vec();
                self.throw_if(st, pc, &below, at);
            }
        }
        self.stack.truncate(d - pops);
        self.stack.extend(std::iter::repeat_n(Entry::Boxed, pushes));
        true
    }

    /// Exit before the op at `pc` when the slot at address `p` is in its TDZ (the interpreter
    /// throws the ReferenceError).
    fn slot_tdz_exit(&mut self, p: V, pc: usize) {
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let e = self.i32c(TAG_EMPTY as i64);
        let is = self.fb.icmp(IntCC::Eq, tag, e);
        let st = self.stack.clone();
        self.exit_if(is, pc, EXIT_RESUME, &st, st.len());
    }

    /// An op with no fast path: its slow path.
    fn slow_only(&mut self, pc: usize, slow: Slow) -> Result<(), String> {
        self.slow_path(pc, slow);
        Ok(())
    }

    // ---- numbers -----------------------------------------------------------------------------

    /// JS ToInt32 of an F64, branch-free. Below 2^63 in magnitude a saturating truncation to
    /// I64 is exact, and its low 32 bits are the result; at or above, the value is integral and
    /// `x - 2^32 * floor(x / 2^32)` (exact) brings it into [0, 2^32) first. NaN and ±Infinity
    /// come out of that reduction as NaN, which saturates to 0 — ToInt32's answer.
    fn to_int32(&mut self, x: V) -> V {
        if let Some(i) = self.int32_of(x) {
            return i;
        }
        if let Some(i) = self.uint32_of(x) {
            return i;
        }
        if let Some(c) = self.const_to_int32(x) {
            return self.i32c(c as i64);
        }
        if let Some(i) = self.int32_sum(x) {
            return i;
        }
        self.to_int32_raw(x)
    }

    /// ToInt32 of `a + b` / `a - b` where both operands are exact int32s (converted integers
    /// or integral constants): the sum is exact in an F64, so ToInt32 is the wrapping integer
    /// operation.
    fn int32_sum(&mut self, x: V) -> Option<V> {
        let (add, a, b) = self.f64_sum_of(x)?;
        let op = if add { BinaryOp::Iadd } else { BinaryOp::Isub };
        let a = self.int32_operand(a)?;
        let b = self.int32_operand(b)?;
        Some(self.fb.binary(op, a, b))
    }

    /// [`Tr::int32_parts`] of `a + b` / `a - b` where both operands are exact signed int32s:
    /// the sum is an int32 exactly when the checked integer operation does not overflow.
    fn int32_sum_parts(&mut self, x: V) -> Option<(V, V)> {
        let (add, a, b) = self.f64_sum_of(x)?;
        let op = if add {
            CheckedOp::IaddOv
        } else {
            CheckedOp::IsubOv
        };
        // One exact operand suffices: the other's own int32 check stays off the exact one's
        // dependency chain (a loop-carried sum). A non-int32 operand then reports inexact even
        // when the sum would be one (`-1 + 2**31`), which only costs an exit.
        let (a, b, bad) = match (self.signed_int32_operand(a), self.signed_int32_operand(b)) {
            (Some(a), Some(b)) => (a, b, None),
            (Some(a), None) => {
                let (b, bad) = self.int32_parts_raw(b);
                (a, b, Some(bad))
            }
            (None, Some(b)) => {
                let (a, bad) = self.int32_parts_raw(a);
                (a, b, Some(bad))
            }
            (None, None) => return None,
        };
        let (r, ov) = self.fb.checked_binary(op, a, b);
        Some(match bad {
            Some(bad) => (r, self.fb.binary(BinaryOp::Bor, bad, ov)),
            None => (r, ov),
        })
    }

    /// `(is_add, a, b)` when `x` is `a + b` or `a - b` of F64s.
    fn f64_sum_of(&self, x: V) -> Option<(bool, V, V)> {
        match self.def_data(x)? {
            lumen_codegen::InstData::Binary {
                op: BinaryOp::Fadd,
                args: [a, b],
            } => Some((true, a, b)),
            lumen_codegen::InstData::Binary {
                op: BinaryOp::Fsub,
                args: [a, b],
            } => Some((false, a, b)),
            _ => None,
        }
    }

    fn signed_int32_operand(&mut self, v: V) -> Option<V> {
        if let Some(i) = self.int32_of(v) {
            return Some(i);
        }
        let n = self.f64_const_of(v)?;
        let i = n as i32;
        (f64::from(i) == n && !(n == 0.0 && n.is_sign_negative())).then(|| self.i32c(i as i64))
    }

    fn int32_operand(&mut self, v: V) -> Option<V> {
        if let Some(i) = self.int32_of(v).or_else(|| self.uint32_of(v)) {
            return Some(i);
        }
        let n = self.f64_const_of(v)?;
        if n.fract() == 0.0 && (-2147483648.0..4294967296.0).contains(&n) {
            return Some(self.i32c(n as i64 as i32 as i64));
        }
        None
    }

    fn f64_const_of(&self, v: V) -> Option<f64> {
        match self.def_data(v)? {
            lumen_codegen::InstData::F64const { bits } => Some(f64::from_bits(bits)),
            _ => None,
        }
    }

    fn to_int32_raw(&mut self, x: V) -> V {
        #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
        {
            return self.fb.convert(ConvOp::ToJsInt32, Type::I32, x);
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
        {
            // |x| < 2^63: the truncation to I64 is exact and its low 32 bits are ToInt32 (native
            // targets use the plain conversion, as in `to_index`; wasm32's traps, so it saturates).
            // Otherwise (huge, infinite, NaN) reduce modulo 2^32 first, out of line.
            let ax = self.fb.unary(UnaryOp::Fabs, x);
            let lim = self.fb.f64const(9223372036854775808.0);
            let small = self.fb.fcmp(FloatCC::Lt, ax, lim);
            let fast = self.fb.create_block();
            let big = self.fb.create_block();
            let done = self.fb.create_block();
            let r = self.fb.append_block_param(done, Type::I32);
            self.fb.brif(small, fast, &[], big, &[]);
            self.fb.seal_block(fast);
            self.fb.seal_block(big);
            self.fb.switch_to_block(fast);
            #[cfg(target_arch = "wasm32")]
            let op = ConvOp::ToSintSat;
            #[cfg(not(target_arch = "wasm32"))]
            let op = ConvOp::ToSint;
            let t = self.fb.convert(op, Type::I64, x);
            let w = self.fb.convert(ConvOp::Wrap, Type::I32, t);
            self.fb.jump(done, &[w]);
            self.fb.switch_to_block(big);
            let w = self.to_int32_big(x);
            self.fb.jump(done, &[w]);
            self.fb.seal_block(done);
            self.fb.switch_to_block(done);
            r
        }
    }

    /// ToInt32 of any F64 (the modular reduction).
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    fn to_int32_big(&mut self, x: V) -> V {
        let ax = self.fb.unary(UnaryOp::Fabs, x);
        let lim = self.fb.f64const(9223372036854775808.0);
        let small = self.fb.fcmp(FloatCC::Lt, ax, lim);
        let two32 = self.fb.f64const(4294967296.0);
        let q = self.fb.binary(BinaryOp::Fdiv, x, two32);
        let f = self.fb.unary(UnaryOp::Floor, q);
        let hi = self.fb.binary(BinaryOp::Fmul, f, two32);
        let m = self.fb.binary(BinaryOp::Fsub, x, hi);
        let y = self.fb.select(small, x, m);
        let t = self.fb.convert(ConvOp::ToSintSat, Type::I64, y);
        self.fb.convert(ConvOp::Wrap, Type::I32, t)
    }

    /// A PTR-typed integer from F64 `x`, only meaningful when `x` is an integer in range (the
    /// callers check the round trip). Native targets use the plain truncation (x86-64 yields
    /// the "integer indefinite" out of range, which never round-trips; AArch64 saturates);
    /// wasm32 must saturate (its plain truncation traps).
    fn to_index(&mut self, x: V) -> V {
        #[cfg(target_arch = "wasm32")]
        let op = ConvOp::ToSintSat;
        #[cfg(not(target_arch = "wasm32"))]
        let op = ConvOp::ToSint;
        self.fb.convert(op, PTR, x)
    }

    /// `js_mod` through [`Helper::Binary`] (which computes Number ⊕ Number exactly like
    /// `run_vm`; never throws for two Numbers), using scratch entries above the stack.
    ///
    /// Two int32 operands with a nonzero divisor take an integer remainder inline: a zero
    /// remainder is `x * 0` (-0 for a negative or -0 dividend, like `js_mod`), and a divisor
    /// of -1 is taken as 1 (same result; no `i32::MIN % -1` trap).
    fn num_mod(&mut self, x: V, y: V) -> Result<V, String> {
        #[cfg(target_arch = "wasm32")]
        let cv = ConvOp::ToSintSat;
        #[cfg(not(target_arch = "wasm32"))]
        let cv = ConvOp::ToSint;
        let xi = self.fb.convert(cv, Type::I32, x);
        let yi = self.fb.convert(cv, Type::I32, y);
        let xb = self.fb.convert(ConvOp::FromSint, Type::F64, xi);
        let yb = self.fb.convert(ConvOp::FromSint, Type::F64, yi);
        let xok = self.fb.fcmp(FloatCC::Eq, xb, x);
        let yok = self.fb.fcmp(FloatCC::Eq, yb, y);
        let zero = self.i32c(0);
        let ynz = self.fb.icmp(IntCC::Ne, yi, zero);
        let ok = self.fb.binary(BinaryOp::Band, xok, yok);
        let ok = self.fb.binary(BinaryOp::Band, ok, ynz);
        let fast = self.fb.create_block();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let r = self.fb.append_block_param(join, Type::F64);
        self.fb.brif(ok, fast, &[], slow, &[]);
        self.fb.seal_block(fast);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(fast);
        let m1 = self.i32c(-1);
        let one = self.i32c(1);
        let is_m1 = self.fb.icmp(IntCC::Eq, yi, m1);
        let yd = self.fb.select(is_m1, one, yi);
        let ri = self.fb.binary(BinaryOp::Srem, xi, yd);
        let rf = self.fb.convert(ConvOp::FromSint, Type::F64, ri);
        let fz = self.fb.f64const(0.0);
        let xz = self.fb.binary(BinaryOp::Fmul, x, fz);
        let rz = self.fb.icmp(IntCC::Eq, ri, zero);
        let res = self.fb.select(rz, xz, rf);
        self.fb.jump(join, &[res]);
        self.fb.switch_to_block(slow);
        let res = self.num_mod_slow(x, y)?;
        self.fb.jump(join, &[res]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        Ok(r)
    }

    fn num_mod_slow(&mut self, x: V, y: V) -> Result<V, String> {
        let d = self.stack.len();
        self.store_entry(d, Entry::Num(x));
        self.store_entry(d + 1, Entry::Num(y));
        let code = self.i32c(bin_code(&Op::Mod)? as i64);
        let (a, b, r) = (self.sptr(d), self.sptr(d + 1), self.sptr(d + 2));
        self.call(Helper::Binary, &[self.frame, code, a, b, r]);
        Ok(self.stack_num(d + 2))
    }

    /// `kind.num(x, y)`.
    fn num_arith(&mut self, kind: ArithKind, x: V, y: V) -> Result<V, String> {
        let bop = match kind {
            ArithKind::Add => return Ok(self.fb.binary(BinaryOp::Fadd, x, y)),
            ArithKind::Sub => return Ok(self.fb.binary(BinaryOp::Fsub, x, y)),
            ArithKind::Mul => return Ok(self.fb.binary(BinaryOp::Fmul, x, y)),
            ArithKind::Div => return Ok(self.fb.binary(BinaryOp::Fdiv, x, y)),
            ArithKind::Mod => return self.num_mod(x, y),
            ArithKind::BitAnd => BinaryOp::Band,
            ArithKind::BitOr => BinaryOp::Bor,
            ArithKind::BitXor => BinaryOp::Bxor,
            // The IR takes shift amounts modulo 32, like `& 31`.
            ArithKind::Shl => BinaryOp::Ishl,
            ArithKind::Shr => BinaryOp::Sshr,
            ArithKind::UShr => BinaryOp::Ushr,
        };
        let a = self.to_int32(x);
        let b = self.to_int32(y);
        let r = self.fb.binary(bop, a, b);
        // A shift by a nonzero constant leaves 31 bits: an int32 (so ToInt32 of it is itself).
        let narrowed = matches!(
            self.def_data(b),
            Some(lumen_codegen::InstData::Iconst { imm, .. }) if imm & 31 != 0
        );
        Ok(if kind == ArithKind::UShr && !narrowed {
            let w = self.fb.convert(ConvOp::Uext, Type::I64, r);
            self.fb.convert(ConvOp::FromSint, Type::F64, w)
        } else {
            self.fb.convert(ConvOp::FromSint, Type::F64, r)
        })
    }

    /// An element op whose key at stack index `k` is Boxed: `num` with the key's F64 when it
    /// holds a Number (`tbl[arr[i]]`), else `other`; the two paths join (see
    /// [`Tr::merge_paths`]).
    fn split_boxed_key(
        &mut self,
        k: usize,
        num: impl FnOnce(&mut Self, V),
        other: impl FnOnce(&mut Self),
    ) -> Result<(), String> {
        let tag = match self.stack[k] {
            Entry::Ref(p, _) => self.fb.load(MemKind::I32U8, p, 0),
            _ => self.stack_tag(k),
        };
        let four = self.i32c(TAG_NUM as i64);
        let is = self.fb.icmp(IntCC::Eq, tag, four);
        let (nb, ob) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(is, nb, &[], ob, &[]);
        let before = self.stack.clone();
        self.fb.seal_block(ob);
        self.fb.switch_to_block(ob);
        other(self);
        let slow = (self.fb.current_block(), std::mem::replace(&mut self.stack, before));
        self.fb.seal_block(nb);
        self.fb.switch_to_block(nb);
        let key = match self.stack[k] {
            Entry::Ref(p, _) => self.fb.load(MemKind::F64, p, VALUE_PAYLOAD),
            _ => self.stack_num(k),
        };
        num(self, key);
        let fast = (self.fb.current_block(), self.stack.clone());
        self.merge_paths(vec![fast, slow])
    }

    /// A receiver entry at stack index `idx`: its address, the index to release when it is
    /// owned (Boxed), and its source when it is borrowed (Ref).
    fn receiver(&mut self, e: Entry, idx: usize) -> (V, Option<usize>, Option<Src>) {
        match e {
            Entry::Ref(p, src) => (p, None, Some(src)),
            _ => (self.sptr(idx), Some(idx), None),
        }
    }

    /// The F64 of entry `e` at index `idx`: unboxed as is, Boxed after a Number tag check that
    /// branches to `slow` otherwise.
    fn num_or_slow(&mut self, e: Entry, idx: usize, slow: Block) -> V {
        match e {
            Entry::Num(x) => x,
            Entry::Ref(p, _) => {
                let tag = self.fb.load(MemKind::I32U8, p, 0);
                let four = self.i32c(TAG_NUM as i64);
                let is = self.fb.icmp(IntCC::Eq, tag, four);
                let ok = self.fb.create_block();
                self.fb.brif(is, ok, &[], slow, &[]);
                self.fb.seal_block(ok);
                self.fb.switch_to_block(ok);
                self.fb.load(MemKind::F64, p, VALUE_PAYLOAD)
            }
            _ => {
                let tag = self.stack_tag(idx);
                let four = self.i32c(TAG_NUM as i64);
                let is = self.fb.icmp(IntCC::Eq, tag, four);
                let ok = self.fb.create_block();
                self.fb.brif(is, ok, &[], slow, &[]);
                self.fb.seal_block(ok);
                self.fb.switch_to_block(ok);
                self.stack_num(idx)
            }
        }
    }

    /// ToBoolean of entry `e` at index `idx` as I32; a Boxed entry is consumed (left trivially
    /// droppable) when `consume`, else read through a clone in scratch.
    fn truthy(&mut self, e: Entry, idx: usize, consume: bool) -> V {
        match e {
            Entry::Num(x) => {
                let z = self.fb.f64const(0.0);
                let nz = self.fb.fcmp(FloatCC::Ne, x, z);
                let ord = self.fb.fcmp(FloatCC::Eq, x, x);
                self.fb.binary(BinaryOp::Band, nz, ord)
            }
            Entry::Bool(b) => b,
            // (Not reached: `prepare` forces the operand.) A clone the Boxed path consumes.
            Entry::Ref(..) if consume => {
                self.store_entry(idx, e);
                self.truthy(Entry::Boxed, idx, true)
            }
            Entry::Ref(p, _) => {
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let r = self.fb.append_block_param(join, Type::I32);
                self.truthy_inline(p, None, join, slow);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                let scratch = self.stack.len();
                let dst = self.sptr(scratch);
                self.call(Helper::Clone, &[dst, p]);
                let t = self.call_status(Helper::ToBoolean, &[self.frame, dst]);
                self.fb.jump(join, &[t]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                r
            }
            Entry::Boxed => {
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let r = self.fb.append_block_param(join, Type::I32);
                let p = self.sptr(idx);
                self.truthy_inline(p, consume.then_some(idx), join, slow);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                let p = if consume {
                    self.sptr(idx)
                } else {
                    let scratch = self.stack.len();
                    let (dst, src) = (self.sptr(scratch), self.sptr(idx));
                    self.call(Helper::Clone, &[dst, src]);
                    dst
                };
                let t = self.call_status(Helper::ToBoolean, &[self.frame, p]);
                self.fb.jump(join, &[t]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                r
            }
        }
    }

    /// ToBoolean of the `Value` at `p` for the common kinds, inline: jumps to `join` (an I32
    /// block parameter) with the truth, or to `slow` (a BigInt, a Symbol, an object whose
    /// `ic_plain` is clear — which covers the one falsy object, `[[IsHTMLDDA]]`). A reference the
    /// value holds is released on the way when `drop_idx` names its stack entry. Seals the
    /// blocks it creates, not `join` / `slow`.
    fn truthy_inline(&mut self, p: V, drop_idx: Option<usize>, join: Block, slow: Block) {
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let zero = self.i32c(0);
        let one = self.i32c(1);
        let test = |tr: &mut Self, t: u8| {
            let c = tr.i32c(t as i64);
            tr.fb.icmp(IntCC::Eq, tag, c)
        };
        let (b_bool, n1) = (self.fb.create_block(), self.fb.create_block());
        let isb = test(self, TAG_BOOL);
        self.fb.brif(isb, b_bool, &[], n1, &[]);
        self.fb.seal_block(b_bool);
        self.fb.seal_block(n1);
        self.fb.switch_to_block(b_bool);
        let byte = self.fb.load(MemKind::I32U8, p, VALUE_BOOL);
        self.fb.jump(join, &[byte]);

        self.fb.switch_to_block(n1);
        let (b_num, n2) = (self.fb.create_block(), self.fb.create_block());
        let isn = test(self, TAG_NUM);
        self.fb.brif(isn, b_num, &[], n2, &[]);
        self.fb.seal_block(b_num);
        self.fb.seal_block(n2);
        self.fb.switch_to_block(b_num);
        let x = self.fb.load(MemKind::F64, p, VALUE_PAYLOAD);
        let z = self.fb.f64const(0.0);
        let nz = self.fb.fcmp(FloatCC::Ne, x, z);
        let ord = self.fb.fcmp(FloatCC::Eq, x, x);
        let t = self.fb.binary(BinaryOp::Band, nz, ord);
        self.fb.jump(join, &[t]);

        self.fb.switch_to_block(n2);
        let n3 = self.fb.create_block();
        let isu = test(self, TAG_UNDEFINED);
        let isl = test(self, TAG_NULL);
        let nullish = self.fb.binary(BinaryOp::Bor, isu, isl);
        self.fb.brif(nullish, join, &[zero], n3, &[]);
        self.fb.seal_block(n3);

        self.fb.switch_to_block(n3);
        let (b_str, n4) = (self.fb.create_block(), self.fb.create_block());
        let iss = test(self, TAG_STR);
        self.fb.brif(iss, b_str, &[], n4, &[]);
        self.fb.seal_block(b_str);
        self.fb.seal_block(n4);
        self.fb.switch_to_block(b_str);
        let h = self.fb.load(PTR_MEM, p, VALUE_PAYLOAD);
        let len = self
            .fb
            .load(MemKind::I32, h, crate::lstr::LSTR_LEN_OFFSET as i32);
        let t = self.fb.icmp(IntCC::Ne, len, zero);
        if let Some(i) = drop_idx {
            self.drop_at(i);
            self.set_stack_tag(i, TAG_UNDEFINED);
        }
        self.fb.jump(join, &[t]);

        self.fb.switch_to_block(n4);
        match layout::ic_plain_offset() {
            Some(off) => {
                let (b_obj, b_plain) = (self.fb.create_block(), self.fb.create_block());
                let iso = test(self, TAG_OBJ);
                self.fb.brif(iso, b_obj, &[], slow, &[]);
                self.fb.seal_block(b_obj);
                self.fb.switch_to_block(b_obj);
                let gc = self.fb.load(PTR_MEM, p, VALUE_PAYLOAD);
                let plain = self.fb.load(MemKind::I32U8, gc, off);
                self.fb.brif(plain, b_plain, &[], slow, &[]);
                self.fb.seal_block(b_plain);
                self.fb.switch_to_block(b_plain);
                if let Some(i) = drop_idx {
                    self.drop_at(i);
                    self.set_stack_tag(i, TAG_UNDEFINED);
                }
                self.fb.jump(join, &[one]);
            }
            None => {
                self.fb.jump(slow, &[]);
            }
        }
    }

    // ---- ops ---------------------------------------------------------------------------------

    fn op(&mut self, pc: usize) -> Result<(), String> {
        let op = self.ops[pc];
        self.prepare(pc);
        let d = self.stack.len();
        if let Op::GetProp(_, c)
        | Op::GetPropThis(_, c)
        | Op::UpdateProp(_, c, _)
        | Op::SetProp(_, c)
        | Op::SetPropDrop(_, c)
        | Op::SetPropThisDrop(_, c) = op
        {
            if layout::site_unrun(self.chunk, c) {
                self.cold_from_here();
            }
        }
        if let (true, Op::InEnv(s), Op::MakeClosure(k, n)) =
            (pc > 0, self.ops[pc.saturating_sub(1)], op)
        {
            // `InEnv` + `MakeClosure`: the closure over the block env.
            self.max_stack = self.max_stack.max(d + 1);
            let (sv, kv, nv, dst) = (
                self.i32c(s as i64),
                self.i32c(k as i64),
                self.i32c(n as i64),
                self.sptr(d),
            );
            self.call(Helper::MakeClosureIn, &[self.frame, sv, kv, nv, dst]);
            self.invalidate_ta();
            self.stack.push(Entry::Boxed);
            return Ok(());
        }
        if pc > 0 && matches!(self.ops[pc - 1], Op::InEnv(_)) {
            // `InEnv` and the closure-creating op after it, run as one generic op.
            let (pops, pushes) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
            self.box_from(d - pops);
            self.max_stack = self.max_stack.max(d - pops + pushes);
            self.call_generic(pc - 1, d - pops, d, pc - 1);
            self.stack.truncate(d - pops);
            self.stack.extend(std::iter::repeat_n(Entry::Boxed, pushes));
            return Ok(());
        }
        // The parts of an inline `Math` call.
        if self.plan.math.contains_key(&pc) {
            return self.math_begin(pc);
        }
        if self.site_get_method(pc) {
            // `GetMethod`: the placeholder receiver stays, a placeholder callee joins it.
            self.set_stack_tag(d, TAG_UNDEFINED);
            self.stack.push(Entry::Boxed);
            return Ok(());
        }
        if self.plan.strm.contains_key(&pc) {
            return self.str_begin(pc);
        }
        if self.plan.strm.values().any(|&c| c == pc) {
            return self.str_call(pc);
        }
        if self.plan.strn.contains_key(&pc) {
            return self.strn_begin(pc);
        }
        if let Some((&g, &(_, cell))) = self.plan.strn.iter().find(|(_, v)| v.0 == pc) {
            return self.strn_call(pc, g, cell, Helper::StrMethod);
        }
        if self.plan.colm.contains_key(&pc) {
            return self.colm_begin(pc);
        }
        if self.plan.dvm.contains_key(&pc) {
            return self.dv_begin(pc);
        }
        if let Some((&g, &(_, cell))) = self.plan.dvm.iter().find(|(_, v)| v.0 == pc) {
            return self.dv_call(pc, g, cell);
        }
        if let Some((&g, &(_, cell))) = self.plan.colm.iter().find(|(_, v)| v.0 == pc) {
            return self.strn_call(pc, g, cell, Helper::CollMethod);
        }
        if self.plan.arrm.contains_key(&pc) {
            return self.arr_begin(pc);
        }
        if self.plan.arrm.values().any(|&c| c == pc) {
            return self.arr_call(pc);
        }
        if let Some(site) = self.plan.math.values().find(|s| s.call == pc).copied() {
            return match site.f {
                Intr::Math(f) => self.math_call(pc, f),
                Intr::Fast(k) => self.fast_call(pc, k),
                Intr::Inline(k) => self.inline_call(pc, k),
                Intr::StrStatic(f) => self.str_static_call(pc, f),
            };
        }
        match op {
            // Region handlers are static (see `Analysis::hs`): nothing to emit.
            Op::PushHandler(_) | Op::PopHandler => {}
            Op::SwitchLK(s, _) => self.switch_table(pc, s)?,
            Op::IterStepL(is, ns) => self.iter_step(pc, is as usize, ns as usize),
            // Runs with the op after it (above).
            Op::InEnv(_) => {}
            // An async body suspends in the interpreter: native code runs up to the `await`
            // (async-design.md §4.6, stage 1), whose operand is materialized on the stack. A
            // loop region containing one re-enters at its header on the next backedge.
            Op::Await => self.exit_now(pc),
            Op::IterRestL(a, b) => {
                if self.kinds[a as usize] == Kind::Boxed && self.kinds[b as usize] == Kind::Boxed {
                    self.generic(pc);
                } else {
                    self.exit_now(pc);
                }
            }
            // Function code (the analysis rejects it in loop regions): the interpreter runs it.
            Op::ForInStepL(..) => self.exit_now(pc),
            Op::IterCloseL(s) => {
                if self.kinds[s as usize] == Kind::Boxed {
                    self.generic(pc);
                } else {
                    self.exit_now(pc);
                }
            }
            // Always abrupt (close in throw mode, rethrow): the interpreter runs it.
            Op::IterAbortL(_) => self.exit_now(pc),
            Op::Throw if !self.hs_cur.is_empty() => {
                // Caught by a region handler: hand the value over as the pending exception.
                self.box_from(d - 1);
                let src = self.sptr(d - 1);
                self.call(Helper::SetException, &[self.frame, src]);
                let below = self.stack[..d - 1].to_vec();
                self.emit_exit(pc, EXIT_THROW, &below, d - 1, None);
            }
            Op::Const(k) => self.push_const(k as usize),
            Op::LoadThis => {
                let p = self.fb.load(PTR_MEM, self.frame, FRAME_THIS);
                self.stack.push(Entry::Ref(p, Src::This));
            }
            Op::LoadCap(n) => {
                let p = self.src_ptr(Src::Cap(n), None);
                self.ptr_or_exit(p, pc);
                self.stack.push(Entry::Ref(p, Src::Cap(n)));
            }
            Op::LoadName(n, c) | Op::LoadNameForCall(n, c) if self.plan.dname.contains_key(&pc) => {
                self.direct_name(pc, n, c, matches!(op, Op::LoadNameForCall(..)));
            }
            Op::LoadName(n, c) if self.plan.name_ref.contains(&pc) => {
                let p = self.src_ptr(Src::Name(n), Some(c));
                self.ptr_or_exit(p, pc);
                self.stack.push(Entry::Ref(p, Src::Name(n)));
            }
            Op::LoadName(n, c) if self.plan.glob_num.contains(&pc) => {
                let p = self.src_ptr(Src::Glob(n), Some(c));
                self.ptr_or_exit(p, pc);
                let miss = self.fb.create_block();
                let bits = layout::entry_word(&mut self.fb, p, 0, miss);
                let f = layout::word_num(&mut self.fb, bits, miss);
                let cont = self.fb.create_block();
                self.fb.jump(cont, &[]);
                self.fb.seal_block(miss);
                self.fb.switch_to_block(miss);
                self.exit_now(pc);
                self.fb.seal_block(cont);
                self.fb.switch_to_block(cont);
                self.stack.push(Entry::Num(f));
            }
            Op::LoadName(n, c) if self.plan.glob_ref.contains(&pc) => {
                // The property's value word, copied (or retained) straight into the entry.
                let p = self.src_ptr(Src::Glob(n), Some(c));
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let z = self.ptrc(0);
                let nonnull = self.fb.icmp(IntCC::Ne, p, z);
                let ok = self.fb.create_block();
                self.fb.brif(nonnull, ok, &[], slow, &[]);
                self.fb.seal_block(ok);
                self.fb.switch_to_block(ok);
                let bits = layout::entry_word(&mut self.fb, p, 0, slow);
                let (tag, payload, is_ref) = layout::word_value(&mut self.fb, bits, slow);
                let dst = self.sptr(d);
                let refb = self.fb.create_block();
                let plain = self.fb.create_block();
                self.fb.brif(is_ref, refb, &[], plain, &[]);
                self.fb.seal_block(refb);
                self.fb.seal_block(plain);
                self.fb.switch_to_block(refb);
                let zero = self.i32c(0);
                self.call(Helper::UnpackClone, &[dst, bits, zero]);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(plain);
                self.fb.store(MemKind::I32U8, dst, tag, 0);
                let byte = self.fb.convert(ConvOp::Wrap, Type::I32, payload);
                self.fb.store(MemKind::I32U8, dst, byte, VALUE_BOOL);
                self.fb.store(MemKind::I64, dst, payload, VALUE_PAYLOAD);
                self.fb.jump(join, &[]);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                self.load_name_helper(pc, n, c, Helper::LoadName);
                self.fb.jump(join, &[]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                self.stack.push(Entry::Boxed);
            }
            Op::LoadName(n, c) | Op::LoadNameForCall(n, c) => {
                let h = if matches!(op, Op::LoadName(..)) {
                    Helper::LoadName
                } else {
                    Helper::LoadNameForCall
                };
                self.load_name_helper(pc, n, c, h);
                self.stack.push(Entry::Boxed);
                if h == Helper::LoadNameForCall {
                    self.stack.push(Entry::Boxed);
                }
            }
            Op::StoreNameCached(n, c) if self.plan.name_store.contains_key(&pc) => {
                self.store_name_inline(pc, n, c, self.plan.name_store[&pc]);
            }
            Op::StoreNameCached(n, c) => {
                self.store_entry(d - 1, self.stack[d - 1]);
                let (nv, cv, src) = (self.i32c(n as i64), self.i32c(c as i64), self.sptr(d - 1));
                let st = self.call_js(Helper::StoreName, &[self.frame, nv, cv, src]);
                let below = self.stack[..d - 1].to_vec();
                self.throw_if(st, pc, &below, d - 1);
                self.stack.pop();
            }
            Op::StoreCap(n) => self.store_cap(pc, n)?,
            Op::StoreCapInit(n) => {
                self.store_entry(d - 1, self.stack[d - 1]);
                let (nv, src, one) = (self.i32c(n as i64), self.sptr(d - 1), self.i32c(1));
                let st = self.call_js(Helper::StoreCap, &[self.frame, nv, src, one]);
                let below = self.stack[..d - 1].to_vec();
                self.throw_if(st, pc, &below, d - 1);
                self.stack.pop();
            }
            Op::UpdateCap(n, k) => self.update_ptr(pc, Src::Cap(n), None, k),
            Op::UpdateProp(_, c, k) => {
                match layout::prop_ic(self.chunk, c).filter(|ic| ic.has_own()) {
                    Some(ic) if matches!(self.stack[d - 1], Entry::Boxed | Entry::Ref(..)) => {
                        self.update_prop(pc, &ic, k)
                    }
                    _ => self.generic(pc),
                }
            }
            Op::UpdateNameCached(n, c, k) if self.plan.name_store.contains_key(&pc) => {
                self.update_ptr(pc, Src::NameW(n), Some(c), k)
            }
            Op::New(argc) if self.plan.dnew.contains_key(&pc) => {
                self.plan_new(pc, argc as usize);
            }
            Op::Call(argc) | Op::CallWithThis(argc) | Op::New(argc)
                if self.plan.direct.contains_key(&pc) =>
            {
                self.direct_call(pc, argc as usize, matches!(op, Op::CallWithThis(_)));
            }
            Op::New(argc) => {
                let base = d - argc as usize - 1;
                self.box_from(base);
                let (bv, av, fv) = (self.i32c(base as i64), self.i32c(argc as i64), self.i32c(0));
                self.set_call_site(pc);
                let st = self.call_js(Helper::Construct, &[self.frame, bv, av, fv]);
                let below = self.stack[..base].to_vec();
                self.throw_if(st, pc, &below, base);
                self.stack.truncate(base);
                self.stack.push(Entry::Boxed);
            }
            // A proper tail call: directly within `TAIL_NEST` frames, a self tail call as a loop
            // where it can be. (Only a `this` method body that can neither call nor throw is
            // inlined, see `inline_this`: no frame to release, nothing observable.)
            Op::TailCall(argc, wt) if self.plan.tail_loops.contains(&pc) => {
                self.self_tail(pc, argc as usize, wt);
            }
            Op::TailCall(argc, wt) if self.plan.direct.contains_key(&pc) => {
                self.direct_call(pc, argc as usize, wt);
            }
            Op::Call(argc) | Op::CallWithThis(argc) | Op::TailCall(argc, _) => {
                let with_this = matches!(op, Op::CallWithThis(_) | Op::TailCall(_, true));
                let tail = if matches!(op, Op::TailCall(..)) {
                    helpers::CALL_TAIL as i64
                } else {
                    0
                };
                let base = d - argc as usize - 1 - with_this as usize;
                self.box_from(base);
                let atomic_done = if self.plan.atomic_calls.contains(&pc) {
                    Some(self.atomic_call_begin(base, argc as usize))
                } else {
                    None
                };
                let (bv, av, wv) = (
                    self.i32c(base as i64),
                    self.i32c(argc as i64),
                    self.i32c(with_this as i64 | self.await_fused(pc) | tail),
                );
                self.set_call_site(pc);
                let st = self.call_js(Helper::Call, &[self.frame, bv, av, wv]);
                let below = self.stack[..base].to_vec();
                self.throw_if(st, pc, &below, base);
                self.stack.truncate(base);
                self.stack.push(Entry::Boxed);
                if let Some(done) = atomic_done {
                    self.fb.jump(done, &[]);
                    self.fb.seal_block(done);
                    self.fb.switch_to_block(done);
                }
            }
            Op::CallSpread(argc) | Op::CallSpreadThis(argc) => {
                let with_this = matches!(op, Op::CallSpreadThis(_));
                let base = d - argc as usize - 1 - with_this as usize;
                self.box_from(base);
                let (bv, av, wv) = (
                    self.i32c(base as i64),
                    self.i32c(argc as i64),
                    self.i32c(with_this as i64 | self.await_fused(pc)),
                );
                self.set_call_site(pc);
                let st = self.call_js(Helper::CallSpread, &[self.frame, bv, av, wv]);
                let below = self.stack[..base].to_vec();
                self.throw_if(st, pc, &below, base);
                self.stack.truncate(base);
                self.stack.push(Entry::Boxed);
            }
            Op::GetMethod(..) if self.plan.dmethod.contains_key(&pc) && self.direct_method(pc) => {}
            Op::GetMethod(n, c) => {
                // A property read that keeps its receiver (`Helper::GetMethod` is `GetProp`
                // on a borrowed receiver): the inline cache, else that helper.
                self.box_from(d - 1);
                let obj = self.sptr(d - 1);
                let slow = Slow::Prop {
                    n,
                    c,
                    obj: PropObj::Ptr(obj),
                };
                self.prop_read(pc, obj, n, c, None, d, slow, None)?;
            }
            Op::SetPropDrop(n, c) => {
                let obj = self.ref_receiver(d - 2);
                self.prop_write(pc, n, c, obj, Some(d - 2))?;
            }
            Op::SetProp(n, c) => self.set_prop_keep(pc, n, c)?,
            Op::SetPropThisDrop(n, c) => {
                let obj = self.fb.load(PTR_MEM, self.frame, FRAME_THIS);
                self.prop_write(pc, n, c, obj, None)?;
            }
            Op::SetPropLocalDrop(s, n, c) => {
                if self.kinds[s as usize] != Kind::Boxed {
                    self.exit_now(pc);
                    return Ok(());
                }
                let obj = self.slot_ptr(s as usize);
                if self.tdz_slots[s as usize] {
                    self.slot_tdz_exit(obj, pc);
                }
                self.prop_write(pc, n, c, obj, None)?;
            }
            Op::Undef => {
                self.set_stack_tag(d, TAG_UNDEFINED);
                self.stack.push(Entry::Boxed);
            }
            Op::MakeClosure(k, n) => {
                self.max_stack = self.max_stack.max(d + 1);
                let (kv, nv, dst) = (self.i32c(k as i64), self.i32c(n as i64), self.sptr(d));
                self.call(Helper::MakeClosure, &[self.frame, kv, nv, dst]);
                self.invalidate_ta();
                self.stack.push(Entry::Boxed);
            }
            Op::MakeArray(n) | Op::MakeObject(_, n, _) => {
                // The literal from the operands in place (no generic op round trip).
                let n = n as usize;
                self.box_from(d - n);
                self.max_stack = self.max_stack.max(d - n + 1);
                let (bp, nv) = (self.sptr(d - n), self.i32c(n as i64));
                match op {
                    Op::MakeArray(_) => {
                        self.call(Helper::AllocArr, &[self.frame, bp, nv]);
                    }
                    Op::MakeObject(start, _, tidx)
                        if self.lit_template(start, n, tidx).is_some() =>
                    {
                        let t = self.lit_template(start, n, tidx).expect("checked");
                        let tp = self.ptrc(t as i64);
                        self.call(Helper::AllocObj, &[self.frame, tp, bp, nv]);
                    }
                    _ => {
                        let pv = self.i32c(pc as i64);
                        self.call(Helper::MakeLit, &[self.frame, pv, bp, nv]);
                    }
                }
                self.stack.truncate(d - n);
                self.stack.push(Entry::Boxed);
            }
            Op::ArrayAppend => {
                // One element onto the literal under it, in place (no generic op round trip).
                self.box_from(d - 2);
                let (ap, vp) = (self.sptr(d - 2), self.sptr(d - 1));
                self.call(Helper::ArrayAppend, &[ap, vp]);
                self.stack.truncate(d - 2);
                self.stack.push(Entry::Boxed);
            }
            Op::Dup => self.dup(d - 1),
            // Numbers and Booleans destructure; `undefined` / `null` (tags below Bool, with the
            // hole marker) exit so the interpreter throws.
            Op::DestructureGuard => match self.stack[d - 1] {
                Entry::Num(_) | Entry::Bool(_) => {}
                Entry::Boxed | Entry::Ref(..) => {
                    let p = match self.stack[d - 1] {
                        Entry::Ref(p, _) => p,
                        _ => self.sptr(d - 1),
                    };
                    let tag = self.fb.load(MemKind::I32U8, p, 0);
                    let lim = self.i32c(TAG_BOOL as i64);
                    let bad = self.fb.icmp(IntCC::Ult, tag, lim);
                    let st = self.stack.clone();
                    self.exit_if(bad, pc, EXIT_RESUME, &st, d);
                }
            },
            Op::Dup2 => {
                self.dup(d - 2);
                self.dup(d - 1);
            }
            Op::Pop => {
                if self.stack.pop() == Some(Entry::Boxed) {
                    self.drop_at(d - 1);
                }
            }
            Op::Void => {
                if self.stack.pop() == Some(Entry::Boxed) {
                    self.drop_at(d - 1);
                }
                self.set_stack_tag(d - 1, TAG_UNDEFINED);
                self.stack.push(Entry::Boxed);
            }
            Op::LoadLocal(s) => self.load_local(pc, s as usize),
            Op::StoreLocal(s) => self.store_local(pc, s as usize),
            Op::Tdz(s) => {
                let s = s as usize;
                if let Some(flag) = self.tdz[s] {
                    let one = self.i32c(1);
                    self.fb.def_var(flag, one);
                } else if self.vars[s].is_some() {
                    return Err(format!("Tdz of SSA slot {s} without a flag"));
                } else if !self.tdz_dead(pc, s) {
                    self.set_stack_tag(d, TAG_EMPTY);
                    self.move_to_slot(s, d);
                }
            }
            Op::UpdateLocal(s, k) => self.update_local(pc, s as usize, k),
            Op::ArithLL(k, dst, a, b) => {
                self.arith_local(pc, k, dst as usize, Opnd::Slot(a), Opnd::Slot(b))?
            }
            Op::ArithLK(k, dst, a, c) => {
                self.arith_local(pc, k, dst as usize, Opnd::Slot(a), Opnd::Const(c))?
            }
            Op::JumpIfNotCmpLL(k, a, b, t) => {
                self.cmp_local(pc, k, Opnd::Slot(a), Opnd::Slot(b), t as usize)?
            }
            Op::JumpIfNotCmpLK(k, a, c, t) => {
                self.cmp_local(pc, k, Opnd::Slot(a), Opnd::Const(c), t as usize)?
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::UShr
            | Op::Lt
            | Op::Gt
            | Op::Le
            | Op::Ge
            | Op::EqEq
            | Op::NotEq
            | Op::StrictEq
            | Op::StrictNotEq => self.binop(pc, op)?,
            // `x instanceof C`: the cached ordinary-constructor test natively (a primitive `x`
            // included), the full operation otherwise.
            Op::InstanceOf(_) => {
                self.box_from(d - 2);
                let (pa, pb) = (self.sptr(d - 2), self.sptr(d - 1));
                let pcv = self.i32c(pc as i64);
                let st = self.call_status(Helper::InstanceOf, &[self.frame, pcv, pa, pb, pa]);
                let snap = self.stack[..d - 2].to_vec();
                self.throw_or_ran_js(st, pc, &snap, d - 2);
                let r = self.stack_bool(d - 2);
                self.stack.truncate(d - 2);
                self.stack.push(Entry::Bool(r));
            }
            // `key in obj`: straight to `Interp::binary` (the generic route runs a one-op VM).
            Op::GenBin(n) if &*self.chunk.names[n as usize] == "in" => {
                self.box_from(d - 2);
                let (pa, pb, pr) = (self.sptr(d - 2), self.sptr(d - 1), self.sptr(d));
                let code = self.i32c(helpers::BIN_IN as i64);
                let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pb, pr]);
                let snap = self.stack[..d - 2].to_vec();
                self.throw_or_ran_js(st, pc, &snap, d - 2);
                let r = self.call_status(Helper::ToBoolean, &[self.frame, pr]);
                self.stack.truncate(d - 2);
                self.stack.push(Entry::Bool(r));
            }
            Op::Neg | Op::Plus | Op::BitNot => match self.stack[d - 1] {
                Entry::Num(x) => {
                    let r = match op {
                        Op::Neg => self.fb.unary(UnaryOp::Fneg, x),
                        Op::Plus => x,
                        _ => {
                            let i = self.to_int32(x);
                            let m = self.i32c(-1);
                            let n = self.fb.binary(BinaryOp::Bxor, i, m);
                            self.fb.convert(ConvOp::FromSint, Type::F64, n)
                        }
                    };
                    self.stack[d - 1] = Entry::Num(r);
                }
                // `+x` / `-x` of a boxed value: straight to ToNumber / the negation (the generic
                // route runs a one-op VM). `+x` always yields a Number.
                _ if matches!(op, Op::Neg | Op::Plus) => {
                    self.box_from(d - 1);
                    let plus = matches!(op, Op::Plus);
                    let code = if plus {
                        helpers::BIN_PLUS
                    } else {
                        helpers::BIN_NEG
                    };
                    let code = self.i32c(code as i64);
                    // The result lands in the operand's slot (the helper moves the operand out
                    // first).
                    let pa = self.sptr(d - 1);
                    let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pa, pa]);
                    let snap = self.stack[..d - 1].to_vec();
                    self.throw_or_ran_js(st, pc, &snap, d - 1);
                    self.stack.truncate(d - 1);
                    if plus {
                        let r = self.stack_num(d - 1);
                        self.stack.push(Entry::Num(r));
                    } else {
                        self.stack.push(Entry::Boxed);
                    }
                }
                _ => self.generic(pc),
            },
            Op::Not => {
                let e = self.stack[d - 1];
                let t = self.truthy(e, d - 1, true);
                let one = self.i32c(1);
                let r = self.fb.binary(BinaryOp::Bxor, t, one);
                self.stack[d - 1] = Entry::Bool(r);
            }
            Op::TypeofIs(kind, neg) => {
                use crate::bytecode::TypeofKind;
                let known = match self.stack[d - 1] {
                    Entry::Num(_) => Some(kind == TypeofKind::Number),
                    Entry::Bool(_) => Some(kind == TypeofKind::Boolean),
                    Entry::Boxed | Entry::Ref(..) => None,
                };
                match known {
                    Some(k) => {
                        let r = self.i32c((k != neg) as i64);
                        self.stack[d - 1] = Entry::Bool(r);
                    }
                    None => {
                        let r = self.typeof_is(kind, neg);
                        self.stack[d - 1] = Entry::Bool(r);
                    }
                }
            }
            Op::Jump(t) => {
                let t = t as usize;
                if self.in_region(t) {
                    if t <= pc {
                        self.safepoint(t);
                    }
                    let b = self.edge(t <= pc, t)?;
                    self.fb.jump(b, &[]);
                    self.flush_seals();
                } else {
                    // Let the interpreter take the jump: an outward backward jump is an outer
                    // loop's turn (its safepoint and OSR hook).
                    self.exit_now(pc);
                }
            }
            Op::JumpIfFalse(t) => {
                let e = self.stack.pop().expect("depth checked");
                // A borrowed operand is read in place (nothing to release).
                let consume = !matches!(e, Entry::Ref(..));
                let c = self.truthy(e, d - 1, consume);
                self.branch(pc, c, pc + 1, t as usize)?;
            }
            Op::JumpIfFalsePeek(t) | Op::JumpIfTruePeek(t) => {
                let e = self.stack[d - 1];
                let c = self.truthy(e, d - 1, false);
                if matches!(op, Op::JumpIfTruePeek(_)) {
                    self.branch(pc, c, t as usize, pc + 1)?;
                } else {
                    self.branch(pc, c, pc + 1, t as usize)?;
                }
            }
            Op::JumpIfNotNullishPeek(t) => match self.stack[d - 1] {
                Entry::Boxed => {
                    let tag = self.stack_tag(d - 1);
                    let u = self.i32c(TAG_UNDEFINED as i64);
                    let n = self.i32c(TAG_NULL as i64);
                    let a = self.fb.icmp(IntCC::Eq, tag, u);
                    let b = self.fb.icmp(IntCC::Eq, tag, n);
                    let nullish = self.fb.binary(BinaryOp::Bor, a, b);
                    self.branch(pc, nullish, pc + 1, t as usize)?;
                }
                _ => {
                    let st = self.stack.clone();
                    let dst = self.dest(pc, t as usize)?;
                    self.fb.jump(dst.0, &[]);
                    self.flush_seals();
                    self.fill_exit(dst, &st);
                }
            },
            Op::JumpIfNotCmp(k, t) => {
                if k == CmpKind::Lt {
                    self.set_idx_fact(pc);
                }
                let c = self.cmp_stack(pc, k)?;
                self.branch(pc, c, pc + 1, t as usize)?;
            }
            Op::Return => {
                if d != 1 {
                    self.exit_now(pc);
                } else if let Some(cx) = self.inl {
                    let e = self.stack[0];
                    self.inl_return(cx, Some(e));
                } else {
                    let st = self.stack.clone();
                    self.emit_exit(pc, EXIT_RETURN, &st, 1, None);
                }
            }
            Op::ReturnUndef => {
                if d != 0 {
                    self.exit_now(pc);
                } else if let Some(cx) = self.inl {
                    self.inl_return(cx, None);
                } else {
                    self.set_stack_tag(0, TAG_UNDEFINED);
                    self.emit_exit(pc, EXIT_RETURN, &[], 1, None);
                }
            }
            // Let the interpreter throw (and find its handler) / apply the [[Construct]] rule.
            Op::Throw | Op::DerivedReturn => self.exit_now(pc),
            Op::GetElem => match (self.stack[d - 2], self.stack[d - 1]) {
                (Entry::Boxed, Entry::Num(key)) => {
                    let want = self.want_num(pc, d - 2);
                    let obj = self.sptr(d - 2);
                    self.elem_read(
                        pc,
                        obj,
                        key,
                        Some(d - 2),
                        d - 2,
                        want,
                        Slow::Generic,
                        None,
                        None,
                    );
                }
                (Entry::Ref(obj, src), Entry::Num(key)) => {
                    let want = self.want_num(pc, d - 2);
                    let fact = self.idx_fact_at(pc, src);
                    if !want && self.elem_chains(pc, src) {
                        return self.elem_chain(pc, obj, key, d - 2, fact, src);
                    }
                    self.elem_read(
                        pc,
                        obj,
                        key,
                        None,
                        d - 2,
                        want,
                        Slow::Generic,
                        fact,
                        Some(src),
                    );
                }
                (o @ (Entry::Boxed | Entry::Ref(..)), kv @ (Entry::Boxed | Entry::Ref(..))) => self.split_boxed_key(
                    d - 1,
                    |t, key| {
                        let (obj, drop, src) = t.receiver(o, d - 2);
                        t.elem_read(pc, obj, key, drop, d - 2, false, Slow::Generic, None, src);
                    },
                    |t| {
                        // A String key on a plain object: a data property natively.
                        let (obj, own_obj) = match o {
                            Entry::Ref(p, _) => (p, None),
                            _ => (t.sptr(d - 2), Some(d - 2)),
                        };
                        let (kp, own_key) = match kv {
                            Entry::Ref(p, _) => (p, None),
                            _ => (t.sptr(d - 1), Some(d - 1)),
                        };
                        t.elem_get_str(pc, obj, kp, own_obj, own_key, d - 2);
                        t.stack.truncate(d - 2);
                        t.stack.push(Entry::Boxed);
                    },
                )?,
                _ => self.generic(pc),
            },
            // `obj[key](...)`: the element read leaves the receiver in place under the method.
            Op::GetMethodElem => match (self.stack[d - 2], self.stack[d - 1]) {
                (Entry::Boxed, Entry::Num(key)) => {
                    let obj = self.sptr(d - 2);
                    self.elem_read(pc, obj, key, None, d - 1, false, Slow::Generic, None, None);
                }
                _ => self.generic(pc),
            },
            Op::ArgsLen(s, _) if self.kinds[s as usize] == Kind::Boxed => {
                // The count (a Number) in the slot; a materialized object's `length` in the
                // interpreter.
                let p = self.slot_ptr(s as usize);
                let tag = self.fb.load(MemKind::I32U8, p, 0);
                let tn = self.i32c(TAG_NUM as i64);
                let other = self.fb.icmp(IntCC::Ne, tag, tn);
                let st = self.stack.clone();
                self.exit_if(other, pc, EXIT_RESUME, &st, d);
                let n = self.fb.load(MemKind::F64, p, VALUE_PAYLOAD);
                self.stack.push(Entry::Num(n));
            }
            Op::ArgsGet(s, tag) if self.kinds[s as usize] == Kind::Boxed => {
                let Entry::Num(k) = self.stack[d - 1] else {
                    self.generic(pc);
                    return Ok(());
                };
                // An integer key below the count reads its parameter slot.
                let base = (tag & !crate::bytecode::VIRT_REST) as i64;
                let p = self.slot_ptr(s as usize);
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let chk = self.fb.create_block();
                let t = self.fb.load(MemKind::I32U8, p, 0);
                let tn = self.i32c(TAG_NUM as i64);
                let is_num = self.fb.icmp(IntCC::Eq, t, tn);
                self.fb.brif(is_num, chk, &[], slow, &[]);
                self.fb.seal_block(chk);
                self.fb.switch_to_block(chk);
                let n = self.fb.load(MemKind::F64, p, VALUE_PAYLOAD);
                let z = self.fb.f64const(0.0);
                let ge = self.fb.fcmp(FloatCC::Ge, k, z);
                let lt = self.fb.fcmp(FloatCC::Lt, k, n);
                let inr = self.fb.binary(BinaryOp::Band, ge, lt);
                let fast = self.fb.create_block();
                let idx_b = self.fb.create_block();
                self.fb.brif(inr, idx_b, &[], slow, &[]);
                self.fb.seal_block(idx_b);
                self.fb.switch_to_block(idx_b);
                let ki = self.to_index(k);
                let back = self.fb.convert(ConvOp::FromSint, Type::F64, ki);
                let int = self.fb.fcmp(FloatCC::Eq, back, k);
                self.fb.brif(int, fast, &[], slow, &[]);
                self.fb.seal_block(fast);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(fast);
                let vs = self.ptrc(VALUE_SIZE as i64);
                let off = self.fb.binary(BinaryOp::Imul, ki, vs);
                let bo = self.ptrc(base * VALUE_SIZE as i64);
                let off = self.fb.binary(BinaryOp::Iadd, off, bo);
                let src = self.fb.binary(BinaryOp::Iadd, self.slots, off);
                let dst = self.sptr(d - 1);
                self.clone_mem(dst, src);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(slow);
                self.generic(pc);
                self.fb.jump(join, &[]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
            }
            // A call: the interpreter's op (see `bytecode::virt_apply`) reads the slots.
            Op::ApplyArgs(s, _) if self.kinds[s as usize] == Kind::Boxed => self.generic(pc),
            Op::ArgsLen(..) | Op::ArgsGet(..) | Op::ApplyArgs(..) => self.exit_now(pc),
            Op::MakeRegExp(..) => {
                self.soff(d + 1);
                let (pcv, dst) = (self.i32c(pc as i64), self.sptr(d));
                let r = self
                    .call(Helper::MakeRegExp, &[self.frame, pcv, dst])
                    .expect("MakeRegExp returns a flag");
                self.hit_or_generic(pc, r);
            }
            Op::ToStr => {
                // A primitive other than a Symbol in place; anything else through the generic op.
                self.box_from(d - 1);
                let p = self.sptr(d - 1);
                let r = self
                    .call(Helper::ToStrPrim, &[self.frame, p])
                    .expect("ToStrPrim returns a flag");
                self.hit_or_generic(pc, r);
            }
            Op::Concat(n) => {
                let n = n as usize;
                self.box_from(d - n);
                let (base, nv) = (self.sptr(d - n), self.i32c(n as i64));
                let r = self
                    .call(Helper::ConcatStr, &[self.frame, base, nv])
                    .expect("ConcatStr returns a flag");
                self.hit_or_generic(pc, r);
            }
            Op::DestructureArr(n) => {
                // A pristine dense Array natively; anything else through the generic op.
                self.max_stack = self.max_stack.max(d - 1 + n as usize);
                if (1..=8).contains(&n) {
                    let lent = match self.stack[d - 1] {
                        Entry::Ref(p, _) => Some(p),
                        _ => {
                            self.box_from(d - 1);
                            None
                        }
                    };
                    self.destructure_inline(pc, d, n as usize, lent);
                    return Ok(());
                }
                self.box_from(d - 1);
                let p = self.sptr(d - 1);
                let nv = self.i32c(n as i64);
                let r = self
                    .call(Helper::DestructDense, &[self.frame, nv, p])
                    .expect("DestructDense returns a flag");
                let z = self.i32c(0);
                let hit = self.fb.icmp(IntCC::Ne, r, z);
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                self.fb.brif(hit, join, &[], slow, &[]);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                self.generic(pc);
                self.fb.jump(join, &[]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
            }
            Op::GetElemLocal(s) => {
                if self.kinds[s as usize] != Kind::Boxed {
                    self.exit_now(pc);
                    return Ok(());
                }
                match self.stack[d - 1] {
                    Entry::Num(key) => {
                        let want = self.want_num(pc, d - 1);
                        let obj = self.slot_ptr(s as usize);
                        let fact = self.idx_fact_at(pc, Src::Slot(s));
                        self.elem_read(
                            pc,
                            obj,
                            key,
                            None,
                            d - 1,
                            want,
                            Slow::Generic,
                            fact,
                            Some(Src::Slot(s)),
                        );
                    }
                    Entry::Boxed | Entry::Ref(..) => self.split_boxed_key(
                        d - 1,
                        |t, key| {
                            let obj = t.slot_ptr(s as usize);
                            t.elem_read(
                                pc,
                                obj,
                                key,
                                None,
                                d - 1,
                                false,
                                Slow::Generic,
                                None,
                                Some(Src::Slot(s)),
                            );
                        },
                        // A String key on a plain object: a data property natively.
                        |t| {
                            let obj = t.slot_ptr(s as usize);
                            let (kp, own_key) = match t.stack[d - 1] {
                                Entry::Ref(p, _) => (p, None),
                                _ => (t.sptr(d - 1), Some(d - 1)),
                            };
                            t.elem_get_str(pc, obj, kp, None, own_key, d - 1);
                            t.stack.truncate(d - 1);
                            t.stack.push(Entry::Boxed);
                        },
                    )?,
                    _ => self.generic(pc),
                }
            }
            Op::SetElem | Op::SetElemDrop => {
                let keep = matches!(op, Op::SetElem);
                match (self.stack[d - 3], self.stack[d - 2], self.stack[d - 1]) {
                    (
                        Entry::Boxed,
                        Entry::Num(key),
                        v @ (Entry::Num(_) | Entry::Boxed | Entry::Ref(..)),
                    ) => {
                        let obj = self.sptr(d - 3);
                        self.elem_write(
                            pc,
                            obj,
                            key,
                            v,
                            Some(d - 3),
                            keep,
                            d - 3,
                            Slow::Generic,
                            None,
                        );
                    }
                    (
                        Entry::Ref(obj, src),
                        Entry::Num(key),
                        v @ (Entry::Num(_) | Entry::Boxed | Entry::Ref(..)),
                    ) => {
                        self.elem_write(
                            pc,
                            obj,
                            key,
                            v,
                            None,
                            keep,
                            d - 3,
                            Slow::Generic,
                            Some(src),
                        );
                    }
                    (
                        o @ (Entry::Boxed | Entry::Ref(..)),
                        Entry::Boxed | Entry::Ref(..),
                        v @ (Entry::Num(_) | Entry::Boxed | Entry::Ref(..)),
                    ) => {
                        let kv = self.stack[d - 2];
                        self.split_boxed_key(
                            d - 2,
                            |t, key| {
                                let (obj, drop, src) = t.receiver(o, d - 3);
                                t.elem_write(
                                    pc,
                                    obj,
                                    key,
                                    v,
                                    drop,
                                    keep,
                                    d - 3,
                                    Slow::Generic,
                                    src,
                                );
                            },
                            |t| {
                                let (obj, co) = match o {
                                    Entry::Ref(p, _) => (p, 0),
                                    _ => (t.sptr(d - 3), 1),
                                };
                                let (kp, ck) = match kv {
                                    Entry::Ref(p, _) => (p, 0),
                                    _ => (t.sptr(d - 2), 2),
                                };
                                t.elem_set_str(pc, obj, kp, co | ck, d - 3, keep);
                            },
                        )?
                    }
                    _ => self.generic(pc),
                }
            }
            Op::SetElemLocal(s) | Op::SetElemLocalDrop(s) => {
                let keep = matches!(op, Op::SetElemLocal(_));
                if self.kinds[s as usize] != Kind::Boxed {
                    self.exit_now(pc);
                    return Ok(());
                }
                // The stored value is moved into the element: an owned one.
                self.force(d - 1);
                match (self.stack[d - 2], self.stack[d - 1]) {
                    (Entry::Num(key), v @ (Entry::Num(_) | Entry::Boxed)) => {
                        let obj = self.slot_ptr(s as usize);
                        self.elem_write(
                            pc,
                            obj,
                            key,
                            v,
                            None,
                            keep,
                            d - 2,
                            Slow::Generic,
                            Some(Src::Slot(s)),
                        );
                    }
                    (kv @ (Entry::Boxed | Entry::Ref(..)), v @ (Entry::Num(_) | Entry::Boxed)) => {
                        self.split_boxed_key(
                            d - 2,
                            |t, key| {
                                let obj = t.slot_ptr(s as usize);
                                t.elem_write(
                                    pc,
                                    obj,
                                    key,
                                    v,
                                    None,
                                    keep,
                                    d - 2,
                                    Slow::Generic,
                                    Some(Src::Slot(s)),
                                );
                            },
                            |t| {
                                let obj = t.slot_ptr(s as usize);
                                let (kp, ck) = match kv {
                                    Entry::Ref(p, _) => (p, 0),
                                    _ => (t.sptr(d - 2), 2),
                                };
                                t.elem_set_str(pc, obj, kp, ck, d - 2, keep);
                            },
                        )?
                    }
                    _ => self.generic(pc),
                }
            }
            Op::GetProp(n, c) => match self.stack[d - 1] {
                Entry::Boxed => {
                    let obj = self.sptr(d - 1);
                    let slow = Slow::Prop {
                        n,
                        c,
                        obj: PropObj::Stack(d - 1),
                    };
                    self.prop_read(pc, obj, n, c, Some(d - 1), d - 1, slow, None)?;
                }
                Entry::Ref(obj, src) => {
                    let slow = Slow::Prop {
                        n,
                        c,
                        obj: if src.in_env() {
                            PropObj::Stack(d - 1)
                        } else {
                            PropObj::Ptr(obj)
                        },
                    };
                    if let Some(last) = self.chains(pc, n, c) {
                        self.chain_read(pc, last, obj, c, d - 1, slow)?;
                    } else {
                        self.prop_read(pc, obj, n, c, None, d - 1, slow, Some(src))?;
                    }
                }
                _ => self.generic(pc),
            },
            Op::GetPropThis(n, c) => {
                let obj = self.fb.load(PTR_MEM, self.frame, FRAME_THIS);
                let slow = Slow::Prop {
                    n,
                    c,
                    obj: PropObj::Ptr(obj),
                };
                self.prop_read(pc, obj, n, c, None, d, slow, Some(Src::This))?;
            }
            Op::GetPropLocal(s, n, c) => {
                if self.kinds[s as usize] != Kind::Boxed {
                    self.exit_now(pc);
                    return Ok(());
                }
                let obj = self.slot_ptr(s as usize);
                let slow = Slow::Prop {
                    n,
                    c,
                    obj: if self.tdz_slots[s as usize] {
                        PropObj::Slot(obj)
                    } else {
                        PropObj::Ptr(obj)
                    },
                };
                if let Some(last) = self.chains(pc, n, c) {
                    self.chain_read(pc, last, obj, c, d, slow)?;
                } else {
                    self.prop_read(pc, obj, n, c, None, d, slow, Some(Src::Slot(s)))?;
                }
            }
            Op::ToPropKey => {
                // As `ToPropKeyLocal`, with the base on the stack (forced by `prepare`).
                match self.stack[d - 1] {
                    Entry::Num(_) => {}
                    Entry::Bool(_) | Entry::Ref(..) => self.exit_now(pc),
                    Entry::Boxed => {
                        let tag = self.stack_tag(d - 1);
                        let four = self.i32c(TAG_NUM as i64);
                        let six = self.i32c(TAG_STR as i64);
                        let a = self.fb.icmp(IntCC::Ne, tag, four);
                        let b = self.fb.icmp(IntCC::Ne, tag, six);
                        let other = self.fb.binary(BinaryOp::Band, a, b);
                        let st = self.stack.clone();
                        self.exit_if(other, pc, EXIT_RESUME, &st, d);
                    }
                }
            }
            Op::AppendProp(n, c) => self.append_prop(pc, n, c)?,
            Op::ToPropKeyLocal(s) => {
                // Num and Str keys pass through untouched; anything else needs the coercion
                // (and the base check): the interpreter does it.
                if self.kinds[s as usize] != Kind::Boxed {
                    self.exit_now(pc);
                    return Ok(());
                }
                match self.stack[d - 1] {
                    Entry::Num(_) => {}
                    Entry::Bool(_) | Entry::Ref(..) => self.exit_now(pc),
                    Entry::Boxed => {
                        let tag = self.stack_tag(d - 1);
                        let four = self.i32c(TAG_NUM as i64);
                        let six = self.i32c(TAG_STR as i64);
                        let a = self.fb.icmp(IntCC::Ne, tag, four);
                        let b = self.fb.icmp(IntCC::Ne, tag, six);
                        let other = self.fb.binary(BinaryOp::Band, a, b);
                        let st = self.stack.clone();
                        self.exit_if(other, pc, EXIT_RESUME, &st, d);
                    }
                }
            }
            Op::BlkNew(dst, parent) => {
                let (a, b) = (self.i32c(dst as i64), self.i32c(parent as i64));
                self.call(Helper::BlkNew, &[self.frame, a, b]);
            }
            Op::BlkCopy(s) => {
                let a = self.i32c(s as i64);
                self.call(Helper::BlkCopy, &[self.frame, a]);
            }
            Op::BlkDecl(s, n, k) => {
                let (a, b, c) = (
                    self.i32c(s as i64),
                    self.i32c(n as i64),
                    self.i32c(k as i64),
                );
                self.call(Helper::BlkDecl, &[self.frame, a, b, c]);
            }
            Op::BlkLoad(s, n) => {
                self.max_stack = self.max_stack.max(d + 1);
                let (a, b, dst) = (self.i32c(s as i64), self.i32c(n as i64), self.sptr(d));
                let st = self.call_status(Helper::BlkLoad, &[self.frame, a, b, dst]);
                let below = self.stack.clone();
                self.throw_if(st, pc, &below, d);
                self.stack.push(Entry::Boxed);
            }
            Op::BlkUpdate(..) => {
                let (_, pushes) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
                self.max_stack = self.max_stack.max(d + pushes);
                let (pv, dst) = (self.i32c(pc as i64), self.sptr(d));
                if pushes > 0 {
                    self.set_stack_tag(d, TAG_UNDEFINED);
                }
                let st = self.call_status(Helper::BlkUpdate, &[self.frame, pv, dst]);
                let below = self.stack.clone();
                self.throw_if(st, pc, &below, d);
                self.stack.extend(std::iter::repeat_n(Entry::Boxed, pushes));
            }
            Op::BlkStore(s, n) | Op::BlkInit(s, n) => {
                self.box_from(d - 1);
                let init = matches!(op, Op::BlkInit(..));
                let (a, b, src, iv) = (
                    self.i32c(s as i64),
                    self.i32c(n as i64),
                    self.sptr(d - 1),
                    self.i32c(init as i64),
                );
                let st = self.call_status(Helper::BlkStore, &[self.frame, a, b, src, iv]);
                self.stack.truncate(d - 1);
                let below = self.stack.clone();
                self.throw_if(st, pc, &below, d - 1);
            }
            _ if helpers::generic_ok(&op) => self.generic(pc),
            _ => return Err(format!("unsupported op {op:?} at {pc}")),
        }
        Ok(())
    }

    fn push_const(&mut self, k: usize) {
        let d = self.stack.len();
        let e = match &self.chunk.consts[k] {
            Value::Num(n) => Entry::Num(self.fb.f64const(*n)),
            Value::Bool(b) => Entry::Bool(self.i32c(*b as i64)),
            Value::Undefined => {
                self.set_stack_tag(d, TAG_UNDEFINED);
                Entry::Boxed
            }
            Value::Null => {
                self.set_stack_tag(d, TAG_NULL);
                Entry::Boxed
            }
            _ => {
                let dst = self.sptr(d);
                let src = self.const_ptr(k);
                self.call(Helper::Clone, &[dst, src]);
                Entry::Boxed
            }
        };
        self.stack.push(e);
    }

    /// Push a copy of entry `i`.
    fn dup(&mut self, i: usize) {
        let d = self.stack.len();
        let e = self.stack[i];
        if e == Entry::Boxed {
            let (dst, src) = (self.sptr(d), self.sptr(i));
            self.clone_mem(dst, src);
        }
        self.stack.push(e);
    }

    /// Clone the `Value` at `src` into (uninitialized) `dst`: primitives are a two-word copy,
    /// an object (or a string, whose count sits where an object's does) takes its reference
    /// inline, and a BigInt or Symbol goes through [`Helper::Clone`].
    fn clone_mem(&mut self, dst: V, src: V) {
        let tag = self.fb.load(MemKind::I32U8, src, 0);
        let four = self.i32c(TAG_NUM as i64);
        let big = self.fb.icmp(IntCC::Ugt, tag, four);
        let copy_b = self.fb.create_block();
        let ref_b = self.fb.create_block();
        let inc_b = self.fb.create_block();
        let call_b = self.fb.create_block();
        let done = self.fb.create_block();
        self.fb.brif(big, ref_b, &[], copy_b, &[]);
        self.fb.seal_block(ref_b);

        self.fb.switch_to_block(ref_b);
        let objt = self.i32c(TAG_OBJ as i64);
        let is_obj = self.fb.icmp(IntCC::Eq, tag, objt);
        let rc_so = layout::rc_strong_offset();
        let counted = match rc_so {
            Some(_) => {
                let strt = self.i32c(TAG_STR as i64);
                let is_str = self.fb.icmp(IntCC::Eq, tag, strt);
                self.fb.binary(BinaryOp::Bor, is_obj, is_str)
            }
            None => is_obj,
        };
        self.fb.brif(counted, inc_b, &[], call_b, &[]);
        self.fb.seal_block(inc_b);
        self.fb.seal_block(call_b);

        self.fb.switch_to_block(inc_b);
        let gc = self.fb.load(PTR_MEM, src, VALUE_PAYLOAD);
        let so = rc_so.unwrap_or(crate::value::GC_STRONG_OFFSET as i32);
        self.retain_inline(gc, so);
        self.fb.jump(copy_b, &[]);
        self.fb.seal_block(copy_b);

        // Field by field (tag byte, a Boolean's byte, payload word): the tag was typically
        // just stored as a byte, and a wider reload of it can't be store-forwarded.
        self.fb.switch_to_block(copy_b);
        let b1 = self.fb.load(MemKind::I32U8, src, 1);
        let w1 = self.fb.load(MemKind::I64, src, VALUE_PAYLOAD);
        self.fb.store(MemKind::I32U8, dst, tag, 0);
        self.fb.store(MemKind::I32U8, dst, b1, 1);
        self.fb.store(MemKind::I64, dst, w1, VALUE_PAYLOAD);
        self.fb.jump(done, &[]);

        self.fb.switch_to_block(call_b);
        self.call(Helper::Clone, &[dst, src]);
        self.fb.jump(done, &[]);
        self.fb.seal_block(done);
        self.fb.switch_to_block(done);
    }

    fn ssa_entry(&mut self, s: usize) -> Entry {
        let var = self.vars[s].expect("SSA slot");
        let v = self.fb.use_var(var);
        if self.kinds[s].is_num() {
            let v = if self.kinds[s] == Kind::Int32 {
                self.fb.convert(ConvOp::FromSint, Type::F64, v)
            } else {
                v
            };
            Entry::Num(v)
        } else {
            Entry::Bool(v)
        }
    }

    fn load_local(&mut self, pc: usize, s: usize) {
        let d = self.stack.len();
        if self.vars[s].is_some() {
            self.tdz_guard(s, pc);
            let e = self.ssa_entry(s);
            self.stack.push(e);
        } else {
            // Borrow the slot (the TDZ error comes from the interpreter).
            let _ = d;
            let p = self.slot_ptr(s);
            if self.tdz_slots[s] {
                self.slot_tdz_exit(p, pc);
            }
            self.stack.push(Entry::Ref(p, Src::Slot(s as u16)));
        }
    }

    // ---- names and captures ------------------------------------------------------------------

    /// The cached address of `src`'s binding value (resolving it when the cache is empty); 0
    /// when it cannot be resolved to an address.
    fn src_ptr(&mut self, src: Src, cache: Option<u32>) -> V {
        let Some(&var) = self.ptr_vars.get(&src) else {
            return self.resolve_ptr(src, cache);
        };
        let p0 = self.fb.use_var(var);
        let z = self.ptrc(0);
        let null = self.fb.icmp(IntCC::Eq, p0, z);
        let res = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(null, res, &[], cont, &[]);
        self.fb.seal_block(res);
        self.fb.switch_to_block(res);
        self.fb.mark_cold();
        let p1 = self.resolve_ptr(src, cache);
        self.fb.def_var(var, p1);
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        self.fb.use_var(var)
    }

    fn resolve_ptr(&mut self, src: Src, cache: Option<u32>) -> V {
        match src {
            Src::Name(n) => {
                let nv = self.i32c(n as i64);
                let cv = self.i32c(cache.unwrap_or(u32::MAX) as i64);
                self.call(Helper::NamePtr, &[self.frame, nv, cv])
                    .expect("NamePtr returns an address")
            }
            Src::Cap(n) => {
                let nv = self.i32c(n as i64);
                self.call(Helper::CapPtr, &[self.frame, nv])
                    .expect("CapPtr returns an address")
            }
            Src::Glob(n) if cache.is_some() => {
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let pv = self.fb.append_block_param(join, PTR);
                let has_entry = match self.glob_entry(cache.unwrap_or(0), slow) {
                    Some(p) => {
                        self.fb.jump(join, &[p]);
                        true
                    }
                    None => {
                        self.fb.jump(slow, &[]);
                        false
                    }
                };
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                if has_entry {
                    self.fb.mark_cold();
                }
                let nv = self.i32c(n as i64);
                let cv = self.i32c(cache.unwrap_or(u32::MAX) as i64);
                let p = self
                    .call(Helper::GlobPtr, &[self.frame, nv, cv])
                    .expect("returns an address");
                self.fb.jump(join, &[p]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                pv
            }
            Src::NameW(n) | Src::Glob(n) => {
                let h = if matches!(src, Src::Glob(_)) {
                    Helper::GlobPtr
                } else {
                    Helper::NamePtrW
                };
                let nv = self.i32c(n as i64);
                let cv = self.i32c(cache.unwrap_or(u32::MAX) as i64);
                self.call(h, &[self.frame, nv, cv])
                    .expect("returns an address")
            }
            Src::Slot(s) => self.slot_ptr(s as usize),
            Src::This => self.fb.load(PTR_MEM, self.frame, FRAME_THIS),
            Src::Pin | Src::Borrow => {
                self.err
                    .get_or_insert_with(|| "pinned or lent value resolved as a binding".into());
                self.ptrc(0)
            }
        }
    }

    /// `LoadName(n, c)` / `LoadNameForCall(n, c)` through helper `h` into the entries at the
    /// stack top (not pushed).
    fn load_name_helper(&mut self, pc: usize, n: u32, c: u32, h: Helper) {
        let d = self.stack.len();
        let (nv, cv, dst) = (self.i32c(n as i64), self.i32c(c as i64), self.sptr(d));
        if h == Helper::LoadNameForCall {
            self.soff(d + 1);
        }
        let st = self.call_status(h, &[self.frame, nv, cv, dst]);
        let snap = self.stack.clone();
        // The full lookup may have run a getter.
        self.throw_or_ran_js(st, pc, &snap, d);
    }

    /// After a helper that returns `STATUS_THROW`, `STATUS_OK`, or [`helpers::STATUS_OK_SLOW`]
    /// when it ran JS: exit on a throw (as [`Tr::throw_if`]), and reset every region cache when
    /// JS ran.
    fn throw_or_ran_js(&mut self, st: V, pc: usize, stack: &[Entry], depth: usize) {
        let one = self.i32c(STATUS_THROW as i64);
        let threw = self.fb.icmp(IntCC::Eq, st, one);
        self.exit_if(threw, pc, EXIT_THROW, stack, depth);
        let slow = self.i32c(helpers::STATUS_OK_SLOW as i64);
        let ran = self.fb.icmp(IntCC::Eq, st, slow);
        let inv = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(ran, inv, &[], cont, &[]);
        self.fb.seal_block(inv);
        self.fb.switch_to_block(inv);
        self.invalidate_js();
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    /// `StoreNameCached(n, c)` in place: into a mutable binding holding a trivially droppable
    /// value ([`Src::NameW`]), or a Number / Boolean into a writable global data property
    /// holding one ([`Src::Glob`]); else [`Helper::StoreName`].
    fn store_name_inline(&mut self, pc: usize, n: u32, c: u32, src: Src) {
        let d = self.stack.len();
        let e = self.stack[d - 1];
        let glob = matches!(src, Src::Glob(_));
        let fast = !glob || matches!(e, Entry::Num(_) | Entry::Bool(_));
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        if fast {
            let p = self.src_ptr(src, Some(c));
            let z = self.ptrc(0);
            let nonnull = self.fb.icmp(IntCC::Ne, p, z);
            let ok1 = self.fb.create_block();
            self.fb.brif(nonnull, ok1, &[], slow, &[]);
            self.fb.seal_block(ok1);
            self.fb.switch_to_block(ok1);
            if glob {
                layout::entry_writable(&mut self.fb, p, 0, slow);
                let w = match e {
                    Entry::Num(x) => layout::num_word(&mut self.fb, x),
                    Entry::Bool(b) => layout::bool_word(&mut self.fb, b),
                    _ => unreachable!(),
                };
                layout::entry_store(&mut self.fb, p, 0, w);
            } else {
                let tag = self.fb.load(MemKind::I32U8, p, 0);
                let four = self.i32c(TAG_NUM as i64);
                let trivial = self.fb.icmp(IntCC::Ule, tag, four);
                let ok2 = self.fb.create_block();
                self.fb.brif(trivial, ok2, &[], slow, &[]);
                self.fb.seal_block(ok2);
                self.fb.switch_to_block(ok2);
                match e {
                    Entry::Num(x) => {
                        let t = self.i32c(TAG_NUM as i64);
                        self.fb.store(MemKind::I32U8, p, t, 0);
                        self.fb.store(MemKind::F64, p, x, VALUE_PAYLOAD);
                    }
                    Entry::Bool(b) => {
                        let t = self.i32c(TAG_BOOL as i64);
                        self.fb.store(MemKind::I32U8, p, t, 0);
                        self.fb.store(MemKind::I32U8, p, b, VALUE_BOOL);
                    }
                    _ => {
                        // Move the owned value in bitwise; its old home becomes trivially
                        // droppable.
                        self.store_entry(d - 1, e);
                        let o = self.soff(d - 1);
                        let a = self.fb.load(MemKind::I64, self.stackp, o);
                        let b = self.fb.load(MemKind::I64, self.stackp, o + 8);
                        self.fb.store(MemKind::I64, p, a, 0);
                        self.fb.store(MemKind::I64, p, b, 8);
                        self.set_stack_tag(d - 1, TAG_UNDEFINED);
                    }
                }
            }
            self.fb.jump(join, &[]);
        } else {
            self.fb.jump(slow, &[]);
        }
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        self.store_entry(d - 1, e);
        let (nv, cv, sp) = (self.i32c(n as i64), self.i32c(c as i64), self.sptr(d - 1));
        let st = self.call_js(Helper::StoreName, &[self.frame, nv, cv, sp]);
        let below = self.stack[..d - 1].to_vec();
        self.throw_if(st, pc, &below, d - 1);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.invalidate_src(Src::Name(n));
        self.invalidate_src(src);
        self.stack.pop();
    }

    /// Exit before the op at `pc` when `p` is null (the interpreter does the full lookup).
    fn ptr_or_exit(&mut self, p: V, pc: usize) {
        let z = self.ptrc(0);
        let null = self.fb.icmp(IntCC::Eq, p, z);
        let st = self.stack.clone();
        self.exit_if(null, pc, EXIT_RESUME, &st, st.len());
    }

    /// `StoreCap(n)`: an in-place store when the binding holds a trivially droppable value,
    /// else [`Helper::StoreCap`].
    fn store_cap(&mut self, pc: usize, n: u32) -> Result<(), String> {
        let d = self.stack.len();
        let e = self.stack[d - 1];
        let p = self.src_ptr(Src::Cap(n), None);
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let z = self.ptrc(0);
        let nonnull = self.fb.icmp(IntCC::Ne, p, z);
        let ok1 = self.fb.create_block();
        self.fb.brif(nonnull, ok1, &[], slow, &[]);
        self.fb.seal_block(ok1);
        self.fb.switch_to_block(ok1);
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let four = self.i32c(TAG_NUM as i64);
        let trivial = self.fb.icmp(IntCC::Ule, tag, four);
        let ok2 = self.fb.create_block();
        self.fb.brif(trivial, ok2, &[], slow, &[]);
        self.fb.seal_block(ok2);
        self.fb.switch_to_block(ok2);
        match e {
            Entry::Num(x) => {
                let t = self.i32c(TAG_NUM as i64);
                self.fb.store(MemKind::I32U8, p, t, 0);
                self.fb.store(MemKind::F64, p, x, VALUE_PAYLOAD);
            }
            Entry::Bool(b) => {
                let t = self.i32c(TAG_BOOL as i64);
                self.fb.store(MemKind::I32U8, p, t, 0);
                self.fb.store(MemKind::I32U8, p, b, VALUE_BOOL);
            }
            _ => {
                // Move the owned value in bitwise; its old home becomes trivially droppable.
                let o = self.soff(d - 1);
                let a = self.fb.load(MemKind::I64, self.stackp, o);
                let b = self.fb.load(MemKind::I64, self.stackp, o + 8);
                self.fb.store(MemKind::I64, p, a, 0);
                self.fb.store(MemKind::I64, p, b, 8);
                self.set_stack_tag(d - 1, TAG_UNDEFINED);
            }
        }
        self.fb.jump(join, &[]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        self.store_entry(d - 1, e);
        let (nv, src, zero) = (self.i32c(n as i64), self.sptr(d - 1), self.i32c(0));
        let st = self.call_js(Helper::StoreCap, &[self.frame, nv, src, zero]);
        let below = self.stack[..d - 1].to_vec();
        self.throw_if(st, pc, &below, d - 1);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.invalidate_src(Src::Cap(n));
        self.stack.pop();
        Ok(())
    }

    /// `UpdateCap` / `UpdateNameCached` through `src`: in place on a Number, else the
    /// interpreter's op.
    fn update_ptr(&mut self, pc: usize, src: Src, cache: Option<u32>, k: UpdKind) {
        let d = self.stack.len();
        let pushes = !matches!(k, UpdKind::IncDiscard | UpdKind::DecDiscard);
        let p = self.src_ptr(src, cache);
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let param = pushes.then(|| self.fb.append_block_param(join, Type::F64));
        let z = self.ptrc(0);
        let nonnull = self.fb.icmp(IntCC::Ne, p, z);
        let ok1 = self.fb.create_block();
        self.fb.brif(nonnull, ok1, &[], slow, &[]);
        self.fb.seal_block(ok1);
        self.fb.switch_to_block(ok1);
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let four = self.i32c(TAG_NUM as i64);
        let is = self.fb.icmp(IntCC::Eq, tag, four);
        let ok2 = self.fb.create_block();
        self.fb.brif(is, ok2, &[], slow, &[]);
        self.fb.seal_block(ok2);
        self.fb.switch_to_block(ok2);
        let old = self.fb.load(MemKind::F64, p, VALUE_PAYLOAD);
        let (new, r) = self.upd_step(k, old);
        self.fb.store(MemKind::F64, p, new, VALUE_PAYLOAD);
        let pre = self.stack.clone();
        self.upd_join(pc, k, r, d, slow, join);
        self.invalidate_src(src);
        self.stack = pre;
        if let Some(r) = param {
            self.stack.push(Entry::Num(r));
        }
    }

    /// `UpdateProp` on the receiver on top: in place when the IC finds an own writable data
    /// property holding a Number, else the interpreter's op.
    fn update_prop(&mut self, pc: usize, ic: &layout::PropIc, k: UpdKind) {
        let d = self.stack.len();
        let pushes = !matches!(k, UpdKind::IncDiscard | UpdKind::DecDiscard);
        let (obj, owned) = match self.stack[d - 1] {
            Entry::Ref(p, _) => (p, false),
            _ => (self.sptr(d - 1), true),
        };
        let pre = self.stack.clone();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let param = pushes.then(|| self.fb.append_block_param(join, Type::F64));
        // Every guard precedes the read, leaving only the Number check per iteration.
        let prop = layout::prop_ref(&mut self.fb, obj, ic, slow);
        let old = layout::prop_num_at(&mut self.fb, prop, slow);
        let (new, r) = self.upd_step(k, old);
        layout::prop_put_num(&mut self.fb, prop, new);
        self.seal_current();
        if owned {
            self.drop_at(d - 1);
        }
        self.upd_join(pc, k, r, d - 1, slow, join);
        self.stack = pre[..d - 1].to_vec();
        if let Some(r) = param {
            self.stack.push(Entry::Num(r));
        }
    }

    /// The stored value and the op's result for `old` updated by `k`.
    fn upd_step(&mut self, k: UpdKind, old: V) -> (V, V) {
        let one = self.fb.f64const(1.0);
        let new = if matches!(k, UpdKind::PreInc | UpdKind::PostInc | UpdKind::IncDiscard) {
            self.fb.binary(BinaryOp::Fadd, old, one)
        } else {
            self.fb.binary(BinaryOp::Fsub, old, one)
        };
        let r = match k {
            UpdKind::PostInc | UpdKind::PostDec => old,
            _ => new,
        };
        (new, r)
    }

    /// Ends an inline update: the fast path jumps to `join` with `r` (when the op pushes), and
    /// `slow` runs the interpreter's op, joining with its result left at stack `depth`.
    fn upd_join(&mut self, pc: usize, k: UpdKind, r: V, depth: usize, slow: Block, join: Block) {
        let pushes = !matches!(k, UpdKind::IncDiscard | UpdKind::DecDiscard);
        if pushes {
            self.fb.jump(join, &[r]);
        } else {
            self.fb.jump(join, &[]);
        }
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc);
        if pushes {
            self.slow_to_join(pc, depth, true, join);
        } else {
            self.fb.jump(join, &[]);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
    }

    // ---- calls and properties ----------------------------------------------------------------

    /// `obj.<names[n]> = v` for `v` on top of the stack (popped), `obj` an address; `consume`:
    /// the stack index of a Boxed receiver dropped by the op.
    fn prop_write(
        &mut self,
        pc: usize,
        n: u32,
        c: u32,
        obj: V,
        consume: Option<usize>,
    ) -> Result<(), String> {
        let (pops, _) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
        self.prop_write_pops(pc, n, c, obj, consume, pops)
    }

    /// Whether the `Tdz(s)` at `pc` is dead: `StoreLocal(s)` follows in the same basic block
    /// (`const v = a.b` in a loop body) with only ops between that neither touch slot `s` nor
    /// yield, and no handler is live. Nothing can then read the uninitialized binding: a frame
    /// slot is not visible to other code, an exit resumes before the store (which still
    /// happens), and a throw leaves the frame. The store releases the old value instead.
    fn tdz_dead(&self, pc: usize, s: usize) -> bool {
        if !self.hs_cur.is_empty() {
            return false;
        }
        let other = |x: u16| x as usize != s;
        let mut q = pc + 1;
        while q <= self.backedge && !self.is_leader(q) {
            match self.ops[q] {
                Op::StoreLocal(x) if x as usize == s => return true,
                Op::LoadLocal(x) | Op::GetPropLocal(x, ..) | Op::GetElemLocal(x) if other(x) => {}
                Op::ArithLL(_, x, a, b) if other(x) && other(a) && other(b) => {}
                Op::ArithLK(_, x, a, _) if other(x) && other(a) => {}
                Op::GetProp(..)
                | Op::GetPropThis(..)
                | Op::GetElem
                | Op::Const(_)
                | Op::Undef
                | Op::LoadThis
                | Op::LoadCap(_)
                | Op::Dup
                | Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Neg
                | Op::Plus => {}
                _ => return false,
            }
            q += 1;
        }
        false
    }

    /// When the property read at `pc` (on a receiver it does not own) feeds straight into a
    /// plain property read of its result (`a.b.c`), or an element read of it with a Number key
    /// pushed in between without running JS (`a.b[i]`), the consumer's pc, so
    /// [`Tr::chain_read`] can lend it.
    fn chains(&self, pc: usize, n: u32, c: u32) -> Option<usize> {
        if self.chaining
            || &*self.chunk.names[n as usize] == "length"
            || self.plan.dget.contains_key(&pc)
            || self.plan.dacc.contains_key(&pc)
            || !layout::prop_ic(self.chunk, c).is_some_and(|ic| ic.has_own())
        {
            return None;
        }
        let plain = |q: usize| q <= self.backedge && !self.is_leader(q);
        if plain(pc + 1) && matches!(self.ops[pc + 1], Op::GetProp(..)) {
            return Some(pc + 1);
        }
        let num_key = self.chunk.jit_stack_effect(pc + 1) == Some((0, 1))
            && match self.ops.get(pc + 1) {
                Some(Op::LoadLocal(s) | Op::UpdateLocal(s, _)) => {
                    self.kinds[*s as usize].is_num()
                }
                Some(Op::Const(k)) => matches!(self.chunk.consts[*k as usize], Value::Num(_)),
                _ => false,
            };
        // A fused append rejoining inside the chain would be skipped.
        let rejoin = self
            .pending_append
            .as_ref()
            .is_some_and(|p| (pc + 1..=pc + 2).contains(&p.0));
        (num_key
            && !rejoin
            && plain(pc + 1)
            && plain(pc + 2)
            && matches!(self.ops[pc + 2], Op::GetElem))
        .then_some(pc + 2)
    }

    /// A property read at `pc`, result at entry `at`, whose one consumer is the plain property
    /// or element read at `last` (see [`Tr::chains`]): when the inline cache finds an object, it is lent
    /// to the consumer — stored in the entry without taking a reference, as a [`Src::Borrow`]
    /// Ref the consumer reads in place (its slow path takes a reference first) — which saves
    /// the reference count's increment and the release after the read. Anything else (a
    /// shape the cache has not seen, or a value that is not an object) takes `slow` for the
    /// read and the consumer's slow path too — the inline paths just failed, so emitting them
    /// again would only duplicate code — except a `.length` consumer, which stays inline (a
    /// string's length) and an element read. `body` skips the ops through the consumer.
    fn chain_read(
        &mut self,
        pc: usize,
        last: usize,
        obj: V,
        c: u32,
        at: usize,
        slow: Slow,
    ) -> Result<(), String> {
        let ic = layout::prop_ic(self.chunk, c).ok_or("chained read without a cache")?;
        let pre = self.stack.clone();
        let other = self.fb.create_block();
        let p = match self.chain_vars.get(&pc).copied() {
            Some((rv, ov)) => {
                let hit = self.fb.create_block();
                let found = self.fb.append_block_param(hit, Type::I64);
                let probe = self.fb.create_block();
                let tag = self.fb.load(MemKind::I32U8, obj, 0);
                let objt = self.i32c(TAG_OBJ as i64);
                let is_obj = self.fb.icmp(IntCC::Eq, tag, objt);
                let payload = self.fb.load(HANDLE_AS_I64, obj, VALUE_PAYLOAD);
                let cached_recv = self.fb.use_var(rv);
                let same = self.fb.icmp(IntCC::Eq, payload, cached_recv);
                let ok = self.fb.binary(BinaryOp::Band, is_obj, same);
                let cached = self.fb.use_var(ov);
                self.fb.brif(ok, hit, &[cached], probe, &[]);
                self.fb.seal_block(probe);
                self.fb.switch_to_block(probe);
                self.fb.mark_cold();
                let p = layout::prop_obj(&mut self.fb, obj, &ic, other);
                self.fb.def_var(rv, payload);
                self.fb.def_var(ov, p);
                self.seal_current();
                self.fb.jump(hit, &[p]);
                self.fb.switch_to_block(hit);
                found
            }
            None => layout::prop_obj(&mut self.fb, obj, &ic, other),
        };
        self.seal_current();
        let dst = self.sptr(at);
        let objt = self.i32c(TAG_OBJ as i64);
        self.fb.store(MemKind::I32U8, dst, objt, 0);
        self.fb.store(MemKind::I64, dst, p, VALUE_PAYLOAD);
        self.stack.truncate(at);
        self.stack.push(Entry::Ref(dst, Src::Borrow));
        self.chained_ops(pc + 1, last)?;
        // A result the consumer keeps unboxed leaves the lent object's bits in the entry: stack
        // memory above the depth must stay trivially droppable.
        if !self.fb.is_filled() && self.stack.get(at) != Some(&Entry::Boxed) {
            self.set_stack_tag(at, TAG_UNDEFINED);
        }
        let lent = (self.fb.current_block(), self.stack.clone());
        self.fb.seal_block(other);
        self.fb.switch_to_block(other);
        self.stack = pre;
        if self.slow_path(pc, slow) && !self.fb.is_filled() {
            let consumer = self.ops[last];
            let inline = match consumer {
                Op::GetProp(n2, _) => &*self.chunk.names[n2 as usize] == "length",
                Op::GetElem => true,
                _ => return Err("chained read without a property consumer".into()),
            };
            if inline {
                self.chained_ops(pc + 1, last)?;
            } else if let Op::GetProp(n2, c2) = consumer {
                let slow2 = Slow::Prop {
                    n: n2,
                    c: c2,
                    obj: PropObj::Stack(at),
                };
                self.slow_path(pc + 1, slow2);
            }
        }
        let plain = (self.fb.current_block(), self.stack.clone());
        self.merge_paths(vec![lent, plain])?;
        self.skip = Some(last);
        Ok(())
    }

    /// Whether the element read at `pc` lends its result to a plain own-property read right
    /// after it (`a[i].name`, see [`Tr::elem_chain`]).
    fn elem_chains(&self, pc: usize, src: Src) -> bool {
        let q = pc + 1;
        if self.chaining
            || q > self.backedge
            || self.is_leader(q)
            || self.ta_first(Some(src))
            || helpers::ta_hot(self.chunk, pc)
            || self.pending_append.as_ref().is_some_and(|p| p.0 == q)
        {
            return false;
        }
        let Op::GetProp(n, c) = self.ops[q] else {
            return false;
        };
        &*self.chunk.names[n as usize] != "length"
            && !self.plan.dget.contains_key(&q)
            && !self.plan.dacc.contains_key(&q)
            && !self.bl_vars.contains_key(&q)
            && layout::prop_ic(self.chunk, c).is_some_and(|ic| ic.has_own())
    }

    /// `a[i].name` with `a` borrowed (`obj`, from `src`) and a Number key: an object element is
    /// lent to the property read at `pc + 1` as a [`Src::Borrow`] Ref (as [`Tr::chain_read`]
    /// does for properties), so the element costs no reference count traffic and never goes
    /// through a Boxed stack entry. Under an in-bounds fact the element word is loaded straight
    /// from the array's element-storage view. Anything else takes the ordinary element read and
    /// property read.
    fn elem_chain(
        &mut self,
        pc: usize,
        obj: V,
        key: V,
        at: usize,
        fact: Option<(Src, u16)>,
        src: Src,
    ) -> Result<(), String> {
        let pre = self.stack.clone();
        let other = self.fb.create_block();
        let view = fact.and_then(|k| Some((*self.idx_vars.get(&k)?, *self.arr_vars.get(&k.0)?)));
        let gc = match view {
            Some((ok_var, a)) => {
                let got = self.fb.create_block();
                let gc = self.fb.append_block_param(got, Type::I64);
                let fast = self.fb.create_block();
                let checked = self.fb.create_block();
                let ok = self.fb.use_var(ok_var);
                self.fb.brif(ok, fast, &[], checked, &[]);
                self.fb.seal_block(fast);
                self.fb.switch_to_block(fast);
                let kind = self.fb.use_var(a.kind);
                let base = self.fb.use_var(a.base);
                let ii = self.to_index(key);
                let g = layout::view_elem_obj(&mut self.fb, kind, base, ii, checked);
                self.seal_current();
                self.fb.jump(got, &[g]);
                self.fb.seal_block(checked);
                self.fb.switch_to_block(checked);
                let bits = layout::elem_get_word(&mut self.fb, obj, key, other);
                let (is_obj, _, g) = layout::word_counted(&mut self.fb, bits);
                layout::guard(&mut self.fb, is_obj, other);
                self.fb.jump(got, &[g]);
                self.fb.seal_block(got);
                self.fb.switch_to_block(got);
                gc
            }
            None => match self.arr_vars.get(&src).copied() {
                // A tracked array without an in-bounds fact: its view (taken by the loop test
                // or refreshed here) and a bounds check.
                Some(a) => {
                    let got = self.fb.create_block();
                    let gc = self.fb.append_block_param(got, Type::I64);
                    let checked = self.fb.create_block();
                    let have = self.fb.create_block();
                    let refresh = self.fb.create_block();
                    let kind = self.fb.use_var(a.kind);
                    let zero = self.i32c(0);
                    let valid = self.fb.icmp(IntCC::Ne, kind, zero);
                    self.fb.brif(valid, have, &[], refresh, &[]);
                    self.fb.seal_block(refresh);
                    self.fb.switch_to_block(refresh);
                    self.fb.mark_cold();
                    let len = layout::length(&mut self.fb, obj, checked);
                    self.seal_current();
                    let (k, base, count) = layout::array_view(&mut self.fb, obj);
                    self.fb.def_var(a.kind, k);
                    self.fb.def_var(a.base, base);
                    self.fb.def_var(a.count, count);
                    self.fb.def_var(a.len, len);
                    let some = self.fb.icmp(IntCC::Ne, k, zero);
                    self.fb.brif(some, have, &[], checked, &[]);
                    self.fb.seal_block(have);
                    self.fb.switch_to_block(have);
                    let kind = self.fb.use_var(a.kind);
                    let base = self.fb.use_var(a.base);
                    let count = self.fb.use_var(a.count);
                    let ii = match self.int32_of(key) {
                        Some(x) if PTR == Type::I64 => self.fb.convert(ConvOp::Sext, PTR, x),
                        Some(x) => x,
                        None => {
                            let i = self.to_index(key);
                            let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                            let exact = self.fb.fcmp(FloatCC::Eq, back, key);
                            layout::guard(&mut self.fb, exact, checked);
                            i
                        }
                    };
                    let inb = self.fb.icmp(IntCC::Ult, ii, count);
                    layout::guard(&mut self.fb, inb, checked);
                    let g = layout::view_elem_obj(&mut self.fb, kind, base, ii, checked);
                    self.seal_current();
                    self.fb.jump(got, &[g]);
                    self.fb.seal_block(checked);
                    self.fb.switch_to_block(checked);
                    let bits = layout::elem_get_word(&mut self.fb, obj, key, other);
                    let (is_obj, _, g) = layout::word_counted(&mut self.fb, bits);
                    layout::guard(&mut self.fb, is_obj, other);
                    self.fb.jump(got, &[g]);
                    self.fb.seal_block(got);
                    self.fb.switch_to_block(got);
                    gc
                }
                None => {
                    let bits = layout::elem_get_word(&mut self.fb, obj, key, other);
                    let (is_obj, _, g) = layout::word_counted(&mut self.fb, bits);
                    layout::guard(&mut self.fb, is_obj, other);
                    g
                }
            },
        };
        self.seal_current();
        let dst = self.sptr(at);
        let objt = self.i32c(TAG_OBJ as i64);
        self.fb.store(MemKind::I32U8, dst, objt, 0);
        self.fb.store(MemKind::I64, dst, gc, VALUE_PAYLOAD);
        self.stack.truncate(at);
        self.stack.push(Entry::Ref(dst, Src::Borrow));
        self.chained_ops(pc + 1, pc + 1)?;
        // A result the consumer keeps unboxed leaves the lent object's bits in the entry: stack
        // memory above the depth must stay trivially droppable.
        if !self.fb.is_filled() && self.stack.get(at) != Some(&Entry::Boxed) {
            self.set_stack_tag(at, TAG_UNDEFINED);
        }
        let lent = (self.fb.current_block(), self.stack.clone());
        self.fb.seal_block(other);
        self.fb.switch_to_block(other);
        self.fb.mark_cold();
        self.stack = pre;
        self.elem_read(
            pc,
            obj,
            key,
            None,
            at,
            false,
            Slow::Generic,
            fact,
            Some(src),
        );
        if !self.fb.is_filled() {
            self.chained_ops(pc + 1, pc + 1)?;
        }
        let plain = (self.fb.current_block(), self.stack.clone());
        self.merge_paths(vec![lent, plain])?;
        self.skip = Some(pc + 1);
        Ok(())
    }

    /// Whether the chained `GetPropLocal` reads of slot `s` can cache the property's object
    /// across iterations (see [`Tr::chain_vars`]): no op of the loop writes slot `s`, writes
    /// a named property, or calls anything, so the only way `s.name` can change is JS running
    /// inside a generic op, which [`Tr::invalidate_js`] clears the cache after, or a String-key
    /// element store, which [`Tr::elem_set_str`] clears it after. Number-key element stores only
    /// reach integer indices natively (anything else is generic). The
    /// slot keeps the receiver alive and the receiver's property keeps the cached object alive.
    /// Variable reads (`LoadName`, `LoadCap`) only fill caches: a getter, proxy or `with` object
    /// behind a name goes through the full lookup, which reports that JS ran.
    fn chain_cached(&self, s: u16) -> bool {
        if self.tdz_slots[s as usize] || self.kinds[s as usize] != Kind::Boxed {
            return false;
        }
        let tail = self.throwing_tail();
        self.ops[self.header..=self.backedge]
            .iter()
            .enumerate()
            .all(|(i, op)| {
                tail[i]
                    || match *op {
                        Op::StoreLocal(x) | Op::UpdateLocal(x, _) => x != s,
                        Op::ArithLL(_, x, ..) | Op::ArithLK(_, x, ..) => x != s,
                        Op::Const(_)
                        | Op::Undef
                        | Op::Dup
                        | Op::Pop
                        | Op::LoadLocal(_)
                        | Op::LoadThis
                        | Op::LoadName(..)
                        | Op::LoadCap(_)
                        | Op::GetProp(..)
                        | Op::GetPropThis(..)
                        | Op::GetPropLocal(..)
                        | Op::GetElem
                        | Op::GetElemLocal(_)
                        | Op::SetElem
                        | Op::SetElemDrop
                        | Op::SetElemLocal(_)
                        | Op::SetElemLocalDrop(_)
                        | Op::Add
                        | Op::Sub
                        | Op::Mul
                        | Op::Div
                        | Op::Mod
                        | Op::BitAnd
                        | Op::BitOr
                        | Op::BitXor
                        | Op::Shl
                        | Op::Shr
                        | Op::UShr
                        | Op::Lt
                        | Op::Gt
                        | Op::Le
                        | Op::Ge
                        | Op::EqEq
                        | Op::NotEq
                        | Op::StrictEq
                        | Op::StrictNotEq
                        | Op::Neg
                        | Op::Plus
                        | Op::Not
                        | Op::BitNot
                        | Op::Jump(_)
                        | Op::JumpIfFalse(_)
                        | Op::JumpIfNotCmp(..)
                        | Op::JumpIfNotCmpLL(..)
                        | Op::JumpIfNotCmpLK(..)
                        | Op::JumpIfFalsePeek(_)
                        | Op::JumpIfTruePeek(_) => true,
                        _ => false,
                    }
            })
    }

    /// Per body op (offset by `header`): whether it belongs to a throwing tail, a straight-line
    /// run entered only at its first op and ending in `Throw`, with no handler anywhere in the
    /// region. Entering it throws out of the region (the interpreter then runs the `Throw`),
    /// and every later entry starts a fresh compiled region, so nothing it does is observed by
    /// a later iteration. Chained reads inside it are left out: they could read a cache that
    /// a call before them made stale.
    fn throwing_tail(&self) -> Vec<bool> {
        let mut tail = vec![false; self.backedge - self.header + 1];
        if self.handlers {
            return tail;
        }
        let straight = |op: &Op| {
            let (falls, target) = successors(op);
            falls
                && target.is_none()
                && !matches!(
                    op,
                    Op::Await
                        | Op::Yield
                        | Op::YieldDelegate(_)
                        | Op::InitialYield
                        | Op::SwitchLK(..)
                        | Op::PushHandler(_)
                        | Op::PopHandler
                        | Op::TailCall(..)
                        | Op::TailCallSpread(..)
                        | Op::GetPropLocal(..)
                )
        };
        for t in self.header..=self.backedge {
            if !matches!(self.ops[t], Op::Throw) {
                continue;
            }
            // Back to the run's entry: a leader, or the op after one that may branch.
            let mut q = t;
            while q > self.header && !self.is_leader(q) && straight(&self.ops[q - 1]) {
                q -= 1;
            }
            tail[q - self.header..=t - self.header].fill(true);
        }
        tail
    }

    /// Emit ops `first..=last` of a chained read (they do not chain in turn).
    fn chained_ops(&mut self, first: usize, last: usize) -> Result<(), String> {
        self.chaining = true;
        let r = (first..=last).try_for_each(|q| self.op(q));
        self.chaining = false;
        r
    }

    /// Join straight-line paths (each its end block and stack state) into one: entries equal
    /// on every live path stay, Numbers and Booleans become block parameters, anything else is
    /// boxed into its stack slot. A path whose block already ended (it exited) is left out.
    fn merge_paths(&mut self, paths: Vec<(Option<Block>, Vec<Entry>)>) -> Result<(), String> {
        let mut live: Vec<(Block, Vec<Entry>)> = Vec::new();
        for (b, st) in paths {
            let Some(b) = b else { continue };
            self.fb.switch_to_block(b);
            if !self.fb.is_filled() {
                live.push((b, st));
            }
        }
        let Some((_, first)) = live.first() else {
            // Every path exited: a filled block stays current (`body` skips to the next leader).
            return Ok(());
        };
        let len = first.len();
        if live.iter().any(|(_, st)| st.len() != len) {
            return Err("chained read paths disagree on the stack depth".into());
        }
        #[derive(Clone, Copy, PartialEq)]
        enum How {
            Same,
            Num,
            Bool,
            Boxed,
        }
        let hows: Vec<How> = (0..len)
            .map(|k| {
                let e0 = live[0].1[k];
                if live.iter().all(|(_, st)| st[k] == e0) {
                    How::Same
                } else if live.iter().all(|(_, st)| matches!(st[k], Entry::Num(_))) {
                    How::Num
                } else if live.iter().all(|(_, st)| matches!(st[k], Entry::Bool(_))) {
                    How::Bool
                } else {
                    How::Boxed
                }
            })
            .collect();
        let join = self.fb.create_block();
        let mut merged = live[0].1.clone();
        for (k, h) in hows.iter().enumerate() {
            match h {
                How::Num => merged[k] = Entry::Num(self.fb.append_block_param(join, Type::F64)),
                How::Bool => merged[k] = Entry::Bool(self.fb.append_block_param(join, Type::I32)),
                How::Boxed => merged[k] = Entry::Boxed,
                How::Same => {}
            }
        }
        for (b, st) in &live {
            self.fb.switch_to_block(*b);
            self.stack = st.clone();
            let mut args = Vec::new();
            for (k, h) in hows.iter().enumerate() {
                match (h, st[k]) {
                    (How::Num, Entry::Num(x)) | (How::Bool, Entry::Bool(x)) => args.push(x),
                    (How::Boxed, e) => self.store_entry(k, e),
                    _ => {}
                }
            }
            self.fb.jump(join, &args);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = merged;
        Ok(())
    }

    /// `SetProp` (`obj, v` -> `v`): the store of `SetPropDrop` with a copy of the value kept
    /// below it. An unboxed value is pushed again after the store. A Boxed or Ref one is
    /// cloned into the receiver's entry while the receiver and the value shift up one, so the
    /// store sees `v', obj, v` (a throw releases `v'`) and leaves `v'`.
    fn set_prop_keep(&mut self, pc: usize, n: u32, c: u32) -> Result<(), String> {
        let d = self.stack.len();
        let (o, v) = (self.stack[d - 2], self.stack[d - 1]);
        if matches!(o, Entry::Num(_) | Entry::Bool(_)) {
            self.generic(pc);
            return Ok(());
        }
        if matches!(v, Entry::Num(_) | Entry::Bool(_)) {
            let obj = self.ref_receiver(d - 2);
            self.prop_write(pc, n, c, obj, Some(d - 2))?;
            self.stack.push(v);
            return Ok(());
        }
        let sp = self.stackp;
        if v == Entry::Boxed {
            let (from, to) = (self.soff(d - 1), self.soff(d));
            self.copy_value(sp, from, sp, to);
        }
        if o == Entry::Boxed {
            let (from, to) = (self.soff(d - 2), self.soff(d - 1));
            self.copy_value(sp, from, sp, to);
        } else if v == Entry::Boxed {
            self.set_stack_tag(d - 1, TAG_UNDEFINED);
        }
        let src = match v {
            Entry::Ref(p, _) => p,
            _ => self.sptr(d),
        };
        let dst = self.sptr(d - 2);
        self.clone_mem(dst, src);
        self.stack.truncate(d - 2);
        self.stack.extend([Entry::Boxed, o, v]);
        let obj = self.ref_receiver(d - 1);
        self.prop_write(pc, n, c, obj, Some(d - 1))
    }

    /// The receiver of a plain property store at entry `i`: a borrowed (Ref) receiver is
    /// written through in place — the inline store runs no JS, so the value it borrows stays
    /// put, and the slow path takes an owned clone first ([`Tr::prop_write_plain`]) — which
    /// saves the clone and release of the receiver around every store.
    fn ref_receiver(&mut self, i: usize) -> V {
        match self.stack[i] {
            Entry::Ref(p, _) => p,
            _ => {
                self.force(i);
                self.sptr(i)
            }
        }
    }

    /// `obj.name += v` (`AppendProp`, stack `obj, lval, v`): with two Numbers it is exactly
    /// `Add` + `SetPropDrop` (a string append needs a string operand), so the sum goes through
    /// the property store's inline cache; anything else runs the fused op generically.
    fn append_prop(&mut self, pc: usize, n: u32, c: u32) -> Result<(), String> {
        let d = self.stack.len();
        let (lval, v) = (self.stack[d - 2], self.stack[d - 1]);
        let numeric = |e: Entry| matches!(e, Entry::Num(_) | Entry::Boxed | Entry::Ref(..));
        if !numeric(lval) || !numeric(v) {
            self.generic(pc);
            return Ok(());
        }
        let pre = self.stack.clone();
        let miss = self.fb.create_block();
        let done = self.fb.create_block();
        let a = self.num_or_slow(lval, d - 2, miss);
        let b = self.num_or_slow(v, d - 1, miss);
        let r = self.fb.binary(BinaryOp::Fadd, a, b);
        // Number operands own nothing: dropping them is a no-op.
        self.stack.truncate(d - 2);
        self.stack.push(Entry::Num(r));
        let obj = self.ref_receiver(d - 3);
        self.prop_write_pops(pc, n, c, obj, Some(d - 3), 2)?;
        self.fb.jump(done, &[]);
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        self.stack = pre;
        self.generic(pc);
        self.fb.jump(done, &[]);
        self.fb.seal_block(done);
        self.fb.switch_to_block(done);
        Ok(())
    }

    /// [`Self::prop_write`] for a store whose value and object are the top `pops` entries.
    fn prop_write_pops(
        &mut self,
        pc: usize,
        n: u32,
        c: u32,
        obj: V,
        consume: Option<usize>,
        pops: usize,
    ) -> Result<(), String> {
        if let Some(a) = self.plan.dacc.get(&pc).cloned() {
            // A setter called directly (see `call::AccSite`).
            let d = self.stack.len();
            let base = d - pops;
            let pre = self.stack.clone();
            let miss = self.fb.create_block();
            let done = self.fb.create_block();
            layout::accessor_probe(
                &mut self.fb,
                obj,
                &a.shapes,
                a.slot,
                a.word as u64,
                true,
                miss,
            );
            let arg = match pre[d - 1] {
                Entry::Boxed => Entry::Ref(self.sptr(d - 1), Src::Pin),
                e => e,
            };
            self.accessor_call(pc, obj, Some(arg));
            let r = self.stack.len() - 1;
            self.drop_at(r);
            self.stack.pop();
            if pre[d - 1] == Entry::Boxed {
                self.drop_at(d - 1);
            }
            if let Some(i) = consume {
                self.drop_at(i);
            }
            self.fb.jump(done, &[]);
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
            self.stack = pre;
            self.prop_write_plain(pc, n, c, obj, consume, pops)?;
            self.fb.jump(done, &[]);
            self.fb.seal_block(done);
            self.fb.switch_to_block(done);
            self.stack.truncate(base);
            return Ok(());
        }
        if let Some(g) = self.plan.dset.get(&pc).cloned() {
            let done = self.fb.create_block();
            if self.inline_setter(obj, consume, &g, done) {
                let base = self.stack.len() - pops;
                self.prop_write_plain(pc, n, c, obj, consume, pops)?;
                self.fb.jump(done, &[]);
                self.fb.seal_block(done);
                self.fb.switch_to_block(done);
                self.stack.truncate(base);
                return Ok(());
            }
        }
        self.prop_write_plain(pc, n, c, obj, consume, pops)
    }

    /// [`Self::prop_write_pops`] without an inlined setter.
    fn prop_write_plain(
        &mut self,
        pc: usize,
        n: u32,
        c: u32,
        obj: V,
        consume: Option<usize>,
        pops: usize,
    ) -> Result<(), String> {
        let d = self.stack.len();
        let base = d - pops;
        // A creation site moves the value into the new entry: an owned one.
        let creates = layout::create_ic(self.chunk, c);
        if !creates.is_empty() {
            self.force(d - 1);
        }
        let v = self.stack[d - 1];
        let pre = self.stack.clone();
        let join = self.fb.create_block();
        let ic = if matches!(v, Entry::Num(_) | Entry::Boxed) {
            layout::prop_ic(self.chunk, c).filter(|ic| ic.has_own())
        } else {
            None
        };
        if let Some(ic) = &ic {
            let miss = self.fb.create_block();
            let x = self.num_or_slow(v, d - 1, miss);
            layout::prop_set_num(&mut self.fb, obj, ic, x, miss);
            self.seal_current();
            match consume {
                // A borrowed receiver owns nothing.
                Some(i) if !matches!(pre[i], Entry::Ref(..)) => self.drop_at(i),
                _ => {}
            }
            self.fb.jump(join, &[]);
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
        }
        if !creates.is_empty() {
            self.stack = pre.clone();
            let miss = self.fb.create_block();
            let w = match v {
                Entry::Num(x) => layout::num_word(&mut self.fb, x),
                Entry::Bool(b) => layout::bool_word(&mut self.fb, b),
                _ => {
                    let p = self.sptr(d - 1);
                    self.value_packed(p)
                }
            };
            layout::prop_create(&mut self.fb, obj, &creates, w, miss);
            if v == Entry::Boxed {
                self.set_stack_tag(d - 1, TAG_UNDEFINED);
            }
            match consume {
                Some(i) if !matches!(pre[i], Entry::Ref(..)) => self.drop_at(i),
                _ => {}
            }
            self.fb.jump(join, &[]);
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
        }
        self.stack = pre;
        self.box_from(d - 1);
        let objp = match consume {
            Some(i) => {
                self.force(i);
                self.sptr(i)
            }
            None => obj,
        };
        let (nv, cv) = (self.i32c(n as i64), self.i32c(c as i64));
        let (vp, kv) = (self.sptr(d - 1), self.i32c(consume.is_some() as i64));
        let st = self.call_js(Helper::SetProp, &[self.frame, nv, cv, objp, vp, kv]);
        let below = self.stack[..base].to_vec();
        self.throw_if(st, pc, &below, base);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack.truncate(base);
        // A property store (even an inline one) may be an array's `length`: drop the views.
        let views: Vec<(Variable, Type)> = self
            .arr_vars
            .values()
            .map(|a| (a.kind, Type::I32))
            .collect();
        self.reset_vars(&views);
        Ok(())
    }

    /// After a helper that did the op at `pc` when its flag `r` is nonzero: the generic op
    /// otherwise. The result is one Boxed entry in place of the op's operands.
    fn hit_or_generic(&mut self, pc: usize, r: V) {
        let (pops, _) = self.chunk.jit_stack_effect(pc).unwrap_or((0, 0));
        let d = self.stack.len();
        let z = self.i32c(0);
        let hit = self.fb.icmp(IntCC::Ne, r, z);
        let gen = self.fb.create_block();
        let join = self.fb.create_block();
        self.fb.brif(hit, join, &[], gen, &[]);
        self.fb.seal_block(gen);
        self.fb.switch_to_block(gen);
        self.generic(pc);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack.truncate(d - pops);
        self.stack.push(Entry::Boxed);
    }

    /// `DestructureArr(n)` of the Boxed value at `d - 1`: when [`Helper::DestructProbe`] holds
    /// and the first `n` elements are dense data elements (`n <= length`), they are read
    /// natively into `d - 1 ..`; else `DestructDense`, then the generic op. A `lent` array (a
    /// Ref entry's address) is read in place, and cloned onto the stack only for the slow path.
    fn destructure_inline(&mut self, pc: usize, d: usize, n: usize, lent: Option<V>) {
        // An owned array moves to a scratch entry above the outputs while they are written.
        self.max_stack = self.max_stack.max(d + n);
        let p = lent.unwrap_or_else(|| self.sptr(d - 1));
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let fast = self.fb.create_block();
        let r = self
            .call(Helper::DestructProbe, &[self.frame, p])
            .expect("DestructProbe returns a flag");
        let z = self.i32c(0);
        let ok = self.fb.icmp(IntCC::Ne, r, z);
        self.fb.brif(ok, fast, &[], slow, &[]);
        self.fb.seal_block(fast);
        self.fb.switch_to_block(fast);
        let base = layout::packed_prefix(&mut self.fb, p, n, slow);
        let mut elems = Vec::with_capacity(n);
        let mut all_num = None;
        for j in 0..n {
            let bits = layout::packed_word(&mut self.fb, base, j, slow);
            let num = layout::is_num_bits(&mut self.fb, bits);
            all_num = Some(match all_num {
                Some(a) => self.fb.binary(BinaryOp::Band, a, num),
                None => num,
            });
            elems.push(bits);
        }
        let all_num = all_num.expect("n >= 1");
        // Every check passed: nothing below can miss.
        if lent.is_none() {
            let (from, to) = (self.soff(d - 1), self.soff(d - 1 + n));
            let w0 = self.fb.load(MemKind::I64, self.stackp, from);
            let w1 = self.fb.load(MemKind::I64, self.stackp, from + 8);
            self.fb.store(MemKind::I64, self.stackp, w0, to);
            self.fb.store(MemKind::I64, self.stackp, w1, to + 8);
        }
        // Straight-line writes, only the words kept live (a branch per element, or a decoded
        // tag and payload per element, costs more than the writes): all Numbers stored
        // directly, else every element (any non-hole word) through `UnpackClone`.
        let refb = self.fb.create_block();
        let plain = self.fb.create_block();
        let done = self.fb.create_block();
        self.fb.brif(all_num, plain, &[], refb, &[]);
        self.fb.seal_block(refb);
        self.fb.seal_block(plain);
        self.fb.switch_to_block(refb);
        for (j, &bits) in elems.iter().enumerate() {
            let dst = self.sptr(d - 1 + j);
            let zero = self.i32c(0);
            self.call(Helper::UnpackClone, &[dst, bits, zero]);
        }
        self.fb.jump(done, &[]);
        self.fb.switch_to_block(plain);
        let four = self.i32c(TAG_NUM as i64);
        for (j, &bits) in elems.iter().enumerate() {
            let dst = self.sptr(d - 1 + j);
            self.fb.store(MemKind::I32U8, dst, four, 0);
            self.fb.store(MemKind::I64, dst, bits, VALUE_PAYLOAD);
        }
        self.fb.jump(done, &[]);
        self.fb.seal_block(done);
        self.fb.switch_to_block(done);
        if lent.is_none() {
            self.drop_at(d - 1 + n);
        }
        self.fb.jump(join, &[]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        let p = match lent {
            Some(src) => {
                let dst = self.sptr(d - 1);
                self.clone_mem(dst, src);
                self.stack[d - 1] = Entry::Boxed;
                dst
            }
            None => p,
        };
        let nv = self.i32c(n as i64);
        let r = self
            .call(Helper::DestructDense, &[self.frame, nv, p])
            .expect("DestructDense returns a flag");
        let z = self.i32c(0);
        let hit = self.fb.icmp(IntCC::Ne, r, z);
        let gen = self.fb.create_block();
        self.fb.brif(hit, join, &[], gen, &[]);
        self.fb.seal_block(gen);
        self.fb.switch_to_block(gen);
        self.generic(pc);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
    }

    // ---- Math intrinsics ---------------------------------------------------------------------

    /// `LoadName(Math)` of an inline `Math.f(..)` site: re-check the guard if JS may have run
    /// since the last check (exit before the site when it fails: the interpreter makes the
    /// call), then push the placeholder receiver.
    fn math_begin(&mut self, pc: usize) -> Result<(), String> {
        if let Some(site) = self
            .plan
            .math
            .get(&pc)
            .copied()
            .filter(|s| s.slot.is_some())
        {
            return self.slot_site_begin(pc, site);
        }
        if self.plan.nested.contains_key(&pc) {
            // Checked with its outer site, and nothing between can run JS.
            self.inl_caps_check(pc);
            let d = self.stack.len();
            self.set_stack_tag(d, TAG_UNDEFINED);
            self.stack.push(Entry::Boxed);
            return Ok(());
        }
        let var = *self
            .math_vars
            .get(&pc)
            .ok_or_else(|| format!("no guard for the Math site at {pc}"))?;
        let ok = self.fb.use_var(var);
        let zero = self.i32c(0);
        let unknown = self.fb.icmp(IntCC::Eq, ok, zero);
        let check = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(unknown, check, &[], cont, &[]);
        self.fb.seal_block(check);
        self.fb.switch_to_block(check);
        let mut g = self.site_guard(pc);
        let mut inner: Vec<usize> = self
            .plan
            .nested
            .iter()
            .filter(|(_, &o)| o == pc)
            .map(|(&q, _)| q)
            .collect();
        inner.sort_unstable();
        for q in inner {
            let gi = self.site_guard(q);
            g = self.fb.binary(BinaryOp::Band, g, gi);
        }
        let zero = self.i32c(0);
        let bad = self.fb.icmp(IntCC::Eq, g, zero);
        let st = self.stack.clone();
        self.exit_if(bad, pc, EXIT_RESUME, &st, st.len());
        let one = self.i32c(1);
        self.fb.def_var(var, one);
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        self.inl_caps_check(pc);
        let d = self.stack.len();
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        if self.plan.math.get(&pc).is_some_and(|s| s.lfc) {
            // `LoadNameForCall`: receiver and callee placeholders at once.
            self.set_stack_tag(d + 1, TAG_UNDEFINED);
            self.stack.push(Entry::Boxed);
        }
        Ok(())
    }

    /// `LoadLocal(s)` of an inlined local-callee site: check the local still holds the function
    /// (by identity, else by body through [`Helper::SlotGuard`]) — exit before the site when it
    /// does not (the interpreter makes the call) — then push the placeholder callee.
    fn slot_site_begin(&mut self, pc: usize, site: Site) -> Result<(), String> {
        let s = site.slot.expect("local-callee site") as usize;
        let Intr::Inline(k) = site.f else {
            return Err(format!("local-callee site at {pc} is not inlined"));
        };
        let (expect, chunk_ptr, caps) = {
            let inl = &self.plan.inl[k];
            (
                inl.expect,
                std::rc::Rc::as_ptr(&inl.chunk) as usize,
                !inl.shape.caps.is_empty() || !inl.probes.is_empty(),
            )
        };
        let off = s as i32 * VALUE_SIZE;
        let tag = self.fb.load(MemKind::I32U8, self.slots, off);
        let obj = self.i32c(TAG_OBJ as i64);
        let is_obj = self.fb.icmp(IntCC::Eq, tag, obj);
        let payload = self.fb.load(HANDLE_AS_I64, self.slots, off + VALUE_PAYLOAD);
        let want = self.fb.iconst(Type::I64, expect as i64);
        let same = self.fb.icmp(IntCC::Eq, payload, want);
        let hit = self.fb.binary(BinaryOp::Band, is_obj, same);
        let slow = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(hit, cont, &[], slow, &[]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        let pcv = self.i32c(pc as i64);
        if caps {
            // The captured bindings are the planned closure's own: another closure of the same
            // code (e.g. one per loop iteration) closes over other bindings. Retire the site.
            self.call(Helper::SiteFailed, &[self.frame, pcv]);
            self.exit_now(pc);
            self.fb.seal_block(cont);
            self.fb.switch_to_block(cont);
            self.inl_caps_check(pc);
            self.inl_probes_check(pc);
            let d = self.stack.len();
            self.set_stack_tag(d, TAG_UNDEFINED);
            self.stack.push(Entry::Boxed);
            return Ok(());
        }
        let sv = self.i32c(s as i64);
        let cp = self.ptrc(chunk_ptr as i64);
        let ok = self.call_status(Helper::SlotGuard, &[self.frame, pcv, sv, cp]);
        let zero = self.i32c(0);
        let bad = self.fb.icmp(IntCC::Eq, ok, zero);
        let st = self.stack.clone();
        self.exit_if(bad, pc, EXIT_RESUME, &st, st.len());
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        self.inl_caps_check(pc);
        let d = self.stack.len();
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    /// The captured variables of the inlined callee at site `pc` still read in place with the
    /// planned kinds (see [`inline`]'s module docs): its closure scope is structurally
    /// unchanged (generation), and each binding is initialized and holds a value of its planned
    /// kind. Checked at every execution (an in-place store may change a kind without running
    /// JS); a miss retires the site and exits before it.
    fn inl_caps_check(&mut self, pc: usize) {
        let Some(Intr::Inline(k)) = self.plan.math.get(&pc).map(|s| s.f) else {
            return;
        };
        let sh = self.plan.inl[k].shape.clone();
        if sh.caps.is_empty() {
            return;
        }
        let so = call::scope_offs().expect("planned with scope offsets");
        let fail = self.fb.create_block();
        let scope = self.ptrc(sh.scope as i64);
        let g = self.fb.load_with(MemKind::I32, scope, so.gen, mem::scope());
        let want = self.i32c(sh.gen as i64);
        let ok = self.fb.icmp(IntCC::Eq, g, want);
        self.guard_to(ok, fail);
        for c in &sh.caps {
            let bd = self.ptrc(c.binding as i64);
            let init = self.fb.load_with(MemKind::I32U8, bd, so.b_init, mem::scope());
            let tag = self.fb.load_with(MemKind::I32U8, bd, so.b_value, mem::scope());
            let t = self.i32c(if c.num { TAG_NUM } else { TAG_BOOL } as i64);
            let same = self.fb.icmp(IntCC::Eq, tag, t);
            let z = self.i32c(0);
            let live = self.fb.icmp(IntCC::Ne, init, z);
            let ok = self.fb.binary(BinaryOp::Band, same, live);
            self.guard_to(ok, fail);
        }
        let cont = self.fb.create_block();
        self.fb.jump(cont, &[]);
        self.fb.seal_block(fail);
        self.fb.switch_to_block(fail);
        let pcv = self.i32c(pc as i64);
        self.call(Helper::SiteFailed, &[self.frame, pcv]);
        self.exit_now(pc);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    /// Whether the op at `pc` is the `GetMethod` of an inline `LoadName GetMethod` site.
    fn site_get_method(&self, pc: usize) -> bool {
        pc > 0
            && self
                .plan
                .math
                .get(&(pc - 1))
                .is_some_and(|s| !s.lfc && s.slot.is_none())
    }

    /// `g` (the identity guard of the inlined callee at site `pc`, I32) and the inline checks of
    /// the `Math` lookups its body makes (`InlSite::probes`): a miss retires the site.
    fn inl_probes_guard(&mut self, pc: usize, k: usize, g: V) -> V {
        let probes = self.plan.inl[k].probes.clone();
        if probes.is_empty() {
            return g;
        }
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        let check = self.fb.create_block();
        let miss = self.fb.create_block();
        let zero = self.i32c(0);
        let held = self.fb.icmp(IntCC::Ne, g, zero);
        self.fb.brif(held, check, &[], join, &[zero]);
        self.fb.seal_block(check);
        self.fb.switch_to_block(check);
        for pr in &probes {
            self.probe_to(pr, miss);
        }
        let one = self.i32c(1);
        self.fb.jump(join, &[one]);
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        let pcv = self.i32c(pc as i64);
        self.call(Helper::SiteFailed, &[self.frame, pcv]);
        let zero = self.i32c(0);
        self.fb.jump(join, &[zero]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        res
    }

    /// The `Math` lookups of the inlined callee at local-callee site `pc` still read the
    /// intrinsics (checked when JS may have run since the last check): a miss retires the site
    /// and exits before it.
    fn inl_probes_check(&mut self, pc: usize) {
        let Some(Intr::Inline(k)) = self.plan.math.get(&pc).map(|s| s.f) else {
            return;
        };
        let probes = self.plan.inl[k].probes.clone();
        let Some(var) = self.math_vars.get(&pc).copied().filter(|_| !probes.is_empty()) else {
            return;
        };
        let known = self.fb.use_var(var);
        let zero = self.i32c(0);
        let unknown = self.fb.icmp(IntCC::Eq, known, zero);
        let check = self.fb.create_block();
        let miss = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(unknown, check, &[], cont, &[]);
        self.fb.seal_block(check);
        self.fb.switch_to_block(check);
        for pr in &probes {
            self.probe_to(pr, miss);
        }
        let one = self.i32c(1);
        self.fb.def_var(var, one);
        self.fb.jump(cont, &[]);
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        let pcv = self.i32c(pc as i64);
        self.call(Helper::SiteFailed, &[self.frame, pcv]);
        self.exit_now(pc);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
    }

    /// The guard of the inline call site starting at `pc` (I32, nonzero = still valid).
    fn site_guard(&mut self, pc: usize) -> V {
        let pcv = self.i32c(pc as i64);
        match self.plan.math.get(&pc).map(|s| s.f) {
            Some(Intr::Fast(k)) => {
                let e = self.ptrc(self.plan.fast[k].expect as i64);
                self.call_status(Helper::FastGuard, &[self.frame, pcv, e])
            }
            Some(Intr::Inline(k)) => {
                let e = self.ptrc(self.plan.inl[k].expect as i64);
                let g = self.call_status(Helper::FastGuard, &[self.frame, pcv, e]);
                self.inl_probes_guard(pc, k, g)
            }
            _ => {
                let probe = self.plan.intr.get(&pc).cloned();
                self.intr_guard(probe, Helper::MathGuard, &[self.frame, pcv])
            }
        }
    }

    /// The `CallWithThis` of a direct `#[op(fast)]` call site: the unboxed arguments (the
    /// planner matched their kinds to the signature) go straight to the entry; receiver and
    /// callee are placeholders. The op cannot throw or run JS.
    fn fast_call(&mut self, pc: usize, k: usize) -> Result<(), String> {
        use FastArg as FastKind;
        let fs = self.plan.fast[k].clone();
        let d = self.stack.len();
        let argc = fs.args.len();
        let mut params = Vec::with_capacity(argc);
        let mut args = Vec::with_capacity(argc);
        for (e, kind) in self.stack[d - argc..]
            .to_vec()
            .into_iter()
            .zip(fs.args.iter().copied())
        {
            let v = match (e, kind) {
                (Entry::Num(x), FastKind::F64) => {
                    params.push(Type::F64);
                    x
                }
                (Entry::Num(x), FastKind::I32 | FastKind::U32) => {
                    params.push(Type::I32);
                    self.to_int32(x)
                }
                (Entry::Bool(b), FastKind::Bool) => {
                    params.push(Type::I32);
                    b
                }
                (other, kind) => {
                    return Err(format!(
                        "fast call argument {other:?} at {pc} is not {kind:?}"
                    ))
                }
            };
            args.push(v);
        }
        let ret: Vec<Type> = match fs.ret {
            FastKind::F64 => vec![Type::F64],
            FastKind::Void => vec![],
            _ => vec![Type::I32],
        };
        let f = self
            .fb
            .func
            .import_function(Signature::new(params, ret), EXT_BASE + fs.ext as u32);
        let r = self.fb.call_fn(f, &args).first().copied();
        self.stack.truncate(d - argc - 2);
        let at = self.stack.len();
        let e = match (fs.ret, r) {
            (FastKind::F64, Some(x)) => Entry::Num(x),
            (FastKind::I32, Some(x)) => Entry::Num(self.fb.convert(ConvOp::FromSint, Type::F64, x)),
            (FastKind::U32, Some(x)) => {
                let w = self.fb.convert(ConvOp::Uext, Type::I64, x);
                Entry::Num(self.fb.convert(ConvOp::FromSint, Type::F64, w))
            }
            (FastKind::Bool, Some(x)) => {
                // Exactly 0 or 1 by contract; normalize anyway (a stray byte must not leak into
                // a `Bool` payload).
                let z = self.i32c(0);
                Entry::Bool(self.fb.icmp(IntCC::Ne, x, z))
            }
            _ => {
                self.set_stack_tag(at, TAG_UNDEFINED);
                Entry::Boxed
            }
        };
        self.stack.push(e);
        Ok(())
    }

    // ---- iteration ---------------------------------------------------------------------------

    /// `IterStepL(is, ns)`: [`Helper::IterStep`] (a pristine array iterator steps without
    /// running JS; anything else runs the full protocol), pushing the value and the has-value
    /// flag as an unboxed Bool for the loop's `JumpIfFalse`.
    fn iter_step(&mut self, pc: usize, is: usize, ns: usize) {
        if self.kinds[is] != Kind::Boxed || self.kinds[ns] != Kind::Boxed {
            self.exit_now(pc);
            return;
        }
        let d = self.stack.len();
        self.soff(d + 1);
        // An encoded Array state (`iter_fast`: the index in the iterator slot, the array in the
        // `next` slot) below the length, over a dense data element: stepped inline. (A
        // Map/Set state's target has no `length` here, and a done state's index is +inf.)
        let join = self.fb.create_block();
        let has_p = self.fb.append_block_param(join, Type::I32);
        let slow = self.fb.create_block();
        let ip = self.slot_ptr(is);
        let np = self.slot_ptr(ns);
        let t = self.fb.load(MemKind::I32U8, ip, 0);
        let four = self.i32c(TAG_NUM as i64);
        let is_num = self.fb.icmp(IntCC::Eq, t, four);
        self.guard_to(is_num, slow);
        let k = self.fb.load(MemKind::F64, ip, VALUE_PAYLOAD);
        let len = layout::length(&mut self.fb, np, slow);
        let inb = self.fb.fcmp(FloatCC::Lt, k, len);
        self.guard_to(inb, slow);
        let bits = layout::elem_get_word(&mut self.fb, np, k, slow);
        let (tag, payload, is_ref) = layout::word_value(&mut self.fb, bits, slow);
        let dst = self.sptr(d);
        let refb = self.fb.create_block();
        let plain = self.fb.create_block();
        let stepped = self.fb.create_block();
        self.fb.brif(is_ref, refb, &[], plain, &[]);
        self.fb.seal_block(refb);
        self.fb.seal_block(plain);
        self.fb.switch_to_block(refb);
        let zero = self.i32c(0);
        self.call(Helper::UnpackClone, &[dst, bits, zero]);
        self.fb.jump(stepped, &[]);
        self.fb.switch_to_block(plain);
        self.fb.store(MemKind::I32U8, dst, tag, 0);
        let byte = self.fb.convert(ConvOp::Wrap, Type::I32, payload);
        self.fb.store(MemKind::I32U8, dst, byte, VALUE_BOOL);
        self.fb.store(MemKind::I64, dst, payload, VALUE_PAYLOAD);
        self.fb.jump(stepped, &[]);
        self.fb.seal_block(stepped);
        self.fb.switch_to_block(stepped);
        let one = self.fb.f64const(1.0);
        let k1 = self.fb.binary(BinaryOp::Fadd, k, one);
        self.fb.store(MemKind::F64, ip, k1, VALUE_PAYLOAD);
        let yes = self.i32c(1);
        self.fb.jump(join, &[yes]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        let (iv, nv, dst) = (self.i32c(is as i64), self.i32c(ns as i64), self.sptr(d));
        let r = self.call_status(Helper::IterStep, &[self.frame, iv, nv, dst]);
        let t = self.i32c(helpers::ITER_THREW as i64);
        let threw = self.fb.icmp(IntCC::Eq, r, t);
        let snap = self.stack.clone();
        self.exit_if(threw, pc, EXIT_THROW, &snap, d);
        let two = self.i32c(2);
        let slow = self.fb.binary(BinaryOp::Band, r, two);
        let inv = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(slow, inv, &[], cont, &[]);
        self.fb.seal_block(inv);
        self.fb.switch_to_block(inv);
        self.invalidate_js();
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        let one = self.i32c(1);
        let has = self.fb.binary(BinaryOp::Band, r, one);
        self.fb.jump(join, &[has]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack.push(Entry::Boxed);
        self.stack.push(Entry::Bool(has_p));
    }

    /// `Math.<f>(args)` on Numbers (the intrinsic's value, bit-identical to the builtin's).
    pub(super) fn math_f64(&mut self, f: MathFn, args: &[V]) -> V {
        let x = args[0];
        match f {
            MathFn::Sqrt => self.fb.unary(UnaryOp::Sqrt, x),
            MathFn::Abs => self.fb.unary(UnaryOp::Fabs, x),
            MathFn::Floor => self.fb.unary(UnaryOp::Floor, x),
            MathFn::Ceil => self.fb.unary(UnaryOp::Ceil, x),
            MathFn::Trunc => self.fb.unary(UnaryOp::Trunc, x),
            MathFn::Round => {
                // floor(x), +1 when the fraction is >= 0.5; -0 for x in [-0.5, 0). NaN, ±Inf and
                // ±0 come through unchanged (x - floor(x) is NaN or 0 for them).
                let fl = self.fb.unary(UnaryOp::Floor, x);
                let frac = self.fb.binary(BinaryOp::Fsub, x, fl);
                let half = self.fb.f64const(0.5);
                let up = self.fb.fcmp(FloatCC::Ge, frac, half);
                let one = self.fb.f64const(1.0);
                let fl1 = self.fb.binary(BinaryOp::Fadd, fl, one);
                let r = self.fb.select(up, fl1, fl);
                let zero = self.fb.f64const(0.0);
                let rz = self.fb.fcmp(FloatCC::Eq, r, zero);
                let neg = self.fb.fcmp(FloatCC::Lt, x, zero);
                let both = self.fb.binary(BinaryOp::Band, rz, neg);
                let nz = self.fb.f64const(-0.0);
                self.fb.select(both, nz, r)
            }
            MathFn::Max => self.fb.binary(BinaryOp::Fmax, x, args[1]),
            MathFn::Min => self.fb.binary(BinaryOp::Fmin, x, args[1]),
            MathFn::Imul => {
                let a = self.to_int32(x);
                let b = self.to_int32(args[1]);
                let m = self.fb.binary(BinaryOp::Imul, a, b);
                self.fb.convert(ConvOp::FromSint, Type::F64, m)
            }
        }
    }

    /// The `CallWithThis` of an inline `Math.f(..)` site: the Number arguments (the planner
    /// admitted only ops producing unboxed Numbers) replace the placeholders with the result.
    fn math_call(&mut self, pc: usize, f: MathFn) -> Result<(), String> {
        let d = self.stack.len();
        let argc = f.arity();
        let mut args = Vec::with_capacity(argc);
        for e in &self.stack[d - argc..] {
            match *e {
                Entry::Num(x) => args.push(x),
                other => return Err(format!("Math argument {other:?} at {pc} is not a Number")),
            }
        }
        let r = self.math_f64(f, &args);
        // Receiver and callee are placeholders (trivially droppable, never materialized).
        self.stack.truncate(d - argc - 2);
        self.stack.push(Entry::Num(r));
        Ok(())
    }

    /// The `CallWithThis` of an inline `String.fromCharCode(x)` / `fromCodePoint(x)` site: the
    /// Number argument (the planner admitted only ops producing an unboxed Number) replaces the
    /// placeholders with the String. Units below 256 are the shared one-character strings; what
    /// the fast arm cannot do (a larger unit, or a `fromCodePoint` argument that throws) goes
    /// through the full call.
    fn str_static_call(&mut self, pc: usize, f: StrStatic) -> Result<(), String> {
        let d = self.stack.len();
        let x = match self.stack[d - 1] {
            Entry::Num(x) => x,
            other => return Err(format!("String argument {other:?} at {pc} is not a Number")),
        };
        let base = d - 3;
        self.unit_append(pc, f, x, base, base);
        let done = self.fb.create_block();
        let miss = self.fb.create_block();
        self.str_static_fast(f, x, base, done, miss);
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        let load = self
            .plan
            .math
            .iter()
            .find(|(_, s)| s.call == pc)
            .map(|(&q, _)| q)
            .ok_or_else(|| format!("no String site for the call at {pc}"))?;
        let (pcv, dst) = (self.i32c(load as i64), self.sptr(base));
        self.set_call_site(pc);
        let st = self.call_js(Helper::StrStaticSlow, &[self.frame, pcv, x, dst]);
        let below = self.stack[..base].to_vec();
        self.throw_if(st, pc, &below, base);
        self.fb.jump(done, &[]);
        self.fb.seal_block(done);
        self.fb.switch_to_block(done);
        self.stack.truncate(base);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    // ---- String intrinsics -------------------------------------------------------------------

    /// The `GetMethod` of an inline `String.prototype` site: the receiver (materialized by
    /// `prepare`) must be a String and the method the intrinsic, checked by
    /// [`Helper::StrGuard`] when JS may have run since the last check or when the receiver is
    /// not a String (the guard then fails: the site is remembered and the code retired). Exits
    /// before the site on failure (the interpreter makes the call); then pushes the placeholder
    /// callee.
    fn str_begin(&mut self, pc: usize) -> Result<(), String> {
        let d = self.stack.len();
        let var = *self
            .math_vars
            .get(&pc)
            .ok_or_else(|| format!("no guard for the String site at {pc}"))?;
        let st = self.stack.clone();
        if st.last() != Some(&Entry::Boxed) {
            // A Number or Boolean receiver: never the String method.
            let pcv = self.i32c(pc as i64);
            self.call(Helper::SiteFailed, &[self.frame, pcv]);
            let yes = self.i32c(1);
            self.exit_if(yes, pc, EXIT_RESUME, &st, d);
        } else {
            let recv = self.sptr(d - 1);
            let tag = self.fb.load(MemKind::I32U8, recv, 0);
            let str_tag = self.i32c(TAG_STR as i64);
            let is_str = self.fb.icmp(IntCC::Eq, tag, str_tag);
            let known = self.fb.use_var(var);
            let zero = self.i32c(0);
            let known = self.fb.icmp(IntCC::Ne, known, zero);
            let fast = self.fb.binary(BinaryOp::Band, is_str, known);
            let check = self.fb.create_block();
            let cont = self.fb.create_block();
            self.fb.brif(fast, cont, &[], check, &[]);
            self.fb.seal_block(check);
            self.fb.switch_to_block(check);
            let pcv = self.i32c(pc as i64);
            let g = self.call_status(Helper::StrGuard, &[self.frame, pcv, recv]);
            let zero = self.i32c(0);
            let bad = self.fb.icmp(IntCC::Eq, g, zero);
            self.exit_if(bad, pc, EXIT_RESUME, &st, d);
            let one = self.i32c(1);
            self.fb.def_var(var, one);
            self.fb.jump(cont, &[]);
            self.fb.seal_block(cont);
            self.fb.switch_to_block(cont);
        }
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    /// The `CallWithThis(1)` of an inline `String.prototype.charCodeAt` site: the unit read
    /// inline from an all-ASCII string, else by [`Helper::StrCodeAt`]; the receiver is dropped,
    /// the callee is a placeholder.
    fn str_call(&mut self, pc: usize) -> Result<(), String> {
        let d = self.stack.len();
        let x = match self.stack.get(d.wrapping_sub(1)) {
            Some(&Entry::Num(x)) if d >= 3 => x,
            other => return Err(format!("String intrinsic argument {other:?} at {pc}")),
        };
        let recv = self.sptr(d - 3);
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let r = self.fb.append_block_param(join, Type::F64);
        let hdr = self.fb.load(PTR_MEM, recv, VALUE_PAYLOAD);
        let u = layout::str_ascii_unit(&mut self.fb, hdr, x, slow);
        let f = self.fb.convert(ConvOp::FromSint, Type::F64, u);
        self.fb.jump(join, &[f]);
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        let v = self
            .call(Helper::StrCodeAt, &[self.frame, recv, x])
            .expect("StrCodeAt returns a Number");
        self.fb.jump(join, &[v]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack.truncate(d - 2);
        self.drop_at(d - 3);
        self.stack.pop();
        self.stack.push(Entry::Num(r));
        Ok(())
    }

    /// The `GetMethod` of a fused `String.prototype` method site: a receiver that is not a
    /// String exits before the site (the interpreter makes the call; the site is remembered, so
    /// the next compile leaves it to the generic path). Pushes the `undefined` placeholder
    /// callee, which the call's helper replaces by reading the method itself.
    fn strn_begin(&mut self, pc: usize) -> Result<(), String> {
        self.tagged_begin(pc, TAG_STR)
    }

    /// The `GetMethod` of a fused Map/Set method site (see [`Tr::strn_begin`]): the receiver
    /// must be an object.
    fn colm_begin(&mut self, pc: usize) -> Result<(), String> {
        self.tagged_begin(pc, TAG_OBJ)
    }

    /// A fused method site's `GetMethod`: a receiver without tag `want` exits before the site
    /// (remembered as failed); then the `undefined` placeholder callee is pushed.
    fn tagged_begin(&mut self, pc: usize, want: u8) -> Result<(), String> {
        let d = self.stack.len();
        let st = self.stack.clone();
        let pcv = self.i32c(pc as i64);
        if st.last() != Some(&Entry::Boxed) {
            self.call(Helper::SiteFailed, &[self.frame, pcv]);
            let yes = self.i32c(1);
            self.exit_if(yes, pc, EXIT_RESUME, &st, d);
        } else {
            let recv = self.sptr(d - 1);
            let tag = self.fb.load(MemKind::I32U8, recv, 0);
            let str_tag = self.i32c(want as i64);
            let is_str = self.fb.icmp(IntCC::Eq, tag, str_tag);
            let bad = self.fb.create_block();
            let cont = self.fb.create_block();
            self.fb.brif(is_str, cont, &[], bad, &[]);
            self.fb.seal_block(bad);
            self.fb.switch_to_block(bad);
            self.call(Helper::SiteFailed, &[self.frame, pcv]);
            let yes = self.i32c(1);
            self.exit_if(yes, pc, EXIT_RESUME, &st, d);
            self.fb.jump(cont, &[]);
            self.fb.seal_block(cont);
            self.fb.switch_to_block(cont);
        }
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    /// The `CallWithThis(argc)` of a fused `String.prototype` method site: the arguments
    /// boxed, then [`Helper::StrMethod`] reads the method and calls it.
    fn strn_call(&mut self, pc: usize, get: usize, cell: usize, h: Helper) -> Result<(), String> {
        let d = self.stack.len();
        let Op::CallWithThis(argc) = self.ops[pc] else {
            return Err(format!("no call for the String method site at {pc}"));
        };
        let base = d - argc as usize - 2;
        self.box_from(base);
        let (gv, bv, av) = (
            self.i32c(get as i64),
            self.i32c(base as i64),
            self.i32c(argc as i64),
        );
        let cv = self.ptrc(cell as i64);
        self.set_call_site(pc);
        let st = self.call_js(h, &[self.frame, gv, bv, av, cv]);
        let below = self.stack[..base].to_vec();
        self.throw_if(st, pc, &below, base);
        self.stack.truncate(base);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    // ---- DataView get/set ----------------------------------------------------------------------

    /// The instruction defining `v`, when it is an instruction result.
    fn def_data(&self, v: V) -> Option<lumen_codegen::InstData> {
        let f = &*self.fb.func;
        match f.values[f.resolve(v).index()].def {
            lumen_codegen::ValueDef::Result(inst, 0) => Some(f.inst(inst).clone()),
            _ => None,
        }
    }

    /// The I32 `x` when F64 `v` is the unsigned reading of `x` (a `>>>` result): ToInt32 of it
    /// is `x` again, bit for bit.
    fn uint32_of(&self, v: V) -> Option<V> {
        let lumen_codegen::InstData::Convert { op, arg, .. } = self.def_data(v)? else {
            return None;
        };
        match op {
            ConvOp::FromUint if self.fb.func.value_type(arg) == Type::I32 => Some(arg),
            ConvOp::FromSint if self.fb.func.value_type(arg) == Type::I64 => {
                match self.def_data(arg)? {
                    lumen_codegen::InstData::Convert {
                        op: ConvOp::Uext,
                        arg: x,
                        ..
                    } => Some(x),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// ToInt32 of an integral F64 constant below 2^53 in magnitude.
    fn const_to_int32(&self, v: V) -> Option<i32> {
        let n = self.f64_const_of(v)?;
        (n.fract() == 0.0 && n.abs() < 9007199254740992.0).then_some(n as i64 as i32)
    }

    /// The I32 `x` when F64 `v` is `x` converted (then ToInt32(v) is `x`).
    fn int32_of(&self, v: V) -> Option<V> {
        match self.def_data(v)? {
            lumen_codegen::InstData::Convert {
                op: ConvOp::FromSint,
                arg,
                ..
            } if self.fb.func.value_type(arg) == Type::I32 => Some(arg),
            _ => None,
        }
    }

    /// ToInt32 of F64 `v`, reusing the integer it was converted from.
    fn to_int32_fast(&mut self, v: V) -> V {
        self.to_int32(v)
    }

    /// Reverse the bytes of the low `bytes` (2, 4 or 8) bytes of `x` (I32, or I64 for 8); for 2
    /// the result is zero-extended.
    fn bswap(&mut self, x: V, bytes: u32) -> V {
        let ty = if bytes == 8 { Type::I64 } else { Type::I32 };
        let c = |t: &mut Self, v: i64| t.fb.iconst(ty, v);
        if bytes == 2 {
            let (s8, ff) = (c(self, 8), c(self, 0xff));
            let hi = self.fb.binary(BinaryOp::Ushr, x, s8);
            let hi = self.fb.binary(BinaryOp::Band, hi, ff);
            let lo = self.fb.binary(BinaryOp::Band, x, ff);
            let lo = self.fb.binary(BinaryOp::Ishl, lo, s8);
            return self.fb.binary(BinaryOp::Bor, hi, lo);
        }
        // Swap the bytes of each 16-bit lane, then (for 8) the lanes of each 32-bit half, then
        // rotate the halves into place.
        let lanes = |t: &mut Self, x: V, sh: i64, mask: i64| {
            let (s, m) = (c(t, sh), c(t, mask));
            let a = t.fb.binary(BinaryOp::Ushr, x, s);
            let a = t.fb.binary(BinaryOp::Band, a, m);
            let b = t.fb.binary(BinaryOp::Band, x, m);
            let b = t.fb.binary(BinaryOp::Ishl, b, s);
            t.fb.binary(BinaryOp::Bor, a, b)
        };
        if bytes == 4 {
            let y = lanes(self, x, 8, 0x00ff_00ff);
            let r = c(self, 16);
            return self.fb.binary(BinaryOp::Rotl, y, r);
        }
        let y = lanes(self, x, 8, 0x00ff_00ff_00ff_00ff);
        let y = lanes(self, y, 16, 0x0000_ffff_0000_ffff);
        let r = c(self, 32);
        self.fb.binary(BinaryOp::Rotl, y, r)
    }

    /// `x` in the byte order `little` asks for (a constant I32 0/1 picks statically; absent is
    /// big-endian).
    fn dv_order(&mut self, x: V, bytes: u32, little: Option<V>) -> V {
        if bytes == 1 {
            return x;
        }
        let known = match little {
            None => Some(false),
            Some(l) => match self.def_data(l) {
                Some(lumen_codegen::InstData::Iconst { imm, .. }) => Some(imm != 0),
                _ => None,
            },
        };
        match known {
            Some(true) => x,
            Some(false) => self.bswap(x, bytes),
            None => {
                let sw = self.bswap(x, bytes);
                self.fb.select(little.expect("dynamic order"), x, sw)
            }
        }
    }

    /// The `GetMethod` of a fused DataView method site: as [`Tr::tagged_begin`] for an object,
    /// but the receiver may stay borrowed (a Ref).
    fn dv_begin(&mut self, pc: usize) -> Result<(), String> {
        let d = self.stack.len();
        let recv = match self.stack.last() {
            Some(&Entry::Ref(p, _)) => p,
            _ => return self.tagged_begin(pc, TAG_OBJ),
        };
        let st = self.stack.clone();
        let pcv = self.i32c(pc as i64);
        let tag = self.fb.load(MemKind::I32U8, recv, 0);
        let ot = self.i32c(TAG_OBJ as i64);
        let is_obj = self.fb.icmp(IntCC::Eq, tag, ot);
        let bad = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(is_obj, cont, &[], bad, &[]);
        self.fb.seal_block(bad);
        self.fb.switch_to_block(bad);
        self.call(Helper::SiteFailed, &[self.frame, pcv]);
        let yes = self.i32c(1);
        self.exit_if(yes, pc, EXIT_RESUME, &st, d);
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    /// The `CallWithThis` of a fused DataView method site (see [`Plan::dvm`]): with a Number
    /// offset (and value), and a Boolean / Number / absent `littleEndian`, a DataView reading
    /// the intrinsic method ([`Helper::DvView`], cached per site until JS runs or a collection)
    /// with the access in bounds loads or stores inline; everything else (including every
    /// throwing case) makes the call through [`Helper::CollMethod`].
    fn dv_call(&mut self, pc: usize, get: usize, cell: usize) -> Result<(), String> {
        let d = self.stack.len();
        let Op::CallWithThis(argc) = self.ops[pc] else {
            return Err(format!("no call for the DataView site at {pc}"));
        };
        let argc = argc as usize;
        let Op::GetMethod(m, _) = self.ops[get] else {
            return Err(format!("no GetMethod for the DataView site at {pc}"));
        };
        let Some((kind, set)) = self
            .chunk
            .names
            .get(m as usize)
            .and_then(|n| crate::builtins::dataview::dv_inline_method(n))
        else {
            return Err(format!("not a DataView method at {get}"));
        };
        let base = d - argc - 2;
        let args = self.stack[base + 2..].to_vec();
        let li = if set { 2 } else { 1 };
        let fast = matches!(args[0], Entry::Num(_))
            && (!set || matches!(args.get(1), Some(Entry::Num(_))))
            && matches!(args.get(li), None | Some(Entry::Num(_) | Entry::Bool(_)));
        let t = match self.dv_vars.get(&pc).copied() {
            Some(t) if fast => t,
            _ => return self.strn_call(pc, get, cell, Helper::CollMethod),
        };
        let Entry::Num(off) = args[0] else {
            return Err(format!("DataView offset at {pc}"));
        };
        let val = match args.get(1) {
            Some(&Entry::Num(v)) if set => Some(v),
            _ => None,
        };
        let little = match args.get(li) {
            Some(&Entry::Bool(b)) => Some(b),
            Some(&Entry::Num(n)) => {
                let z = self.fb.f64const(0.0);
                let nz = self.fb.fcmp(FloatCC::Ne, n, z);
                let ord = self.fb.fcmp(FloatCC::Eq, n, n);
                Some(self.fb.binary(BinaryOp::Band, nz, ord))
            }
            _ => None,
        };
        let want = !set && self.want_num(pc, base);
        let pre = self.stack.clone();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let param = want.then(|| self.fb.append_block_param(join, Type::F64));

        // The view: cached for this receiver, or fresh.
        let borrowed = matches!(pre[base], Entry::Ref(..));
        let recv = match pre[base] {
            Entry::Ref(p, _) => p,
            _ => self.sptr(base),
        };
        let gc = self.fb.load(PTR_MEM, recv, VALUE_PAYLOAD);
        let epa = self.ptrc(&crate::interpreter::GC_EPOCH as *const _ as i64);
        let ep = self.fb.load(MemKind::I32, epa, 0);
        let have = self.fb.create_block();
        let hd = self.fb.append_block_param(have, PTR);
        let hl = self.fb.append_block_param(have, PTR);
        let refresh = self.fb.create_block();
        {
            let (ok, co, ce, cd, cl) = (
                self.fb.use_var(t.ok),
                self.fb.use_var(t.obj),
                self.fb.use_var(t.epoch),
                self.fb.use_var(t.data),
                self.fb.use_var(t.len),
            );
            let same = self.fb.icmp(IntCC::Eq, gc, co);
            let same_ep = self.fb.icmp(IntCC::Eq, ep, ce);
            let hit = self.fb.binary(BinaryOp::Band, ok, same);
            let hit = self.fb.binary(BinaryOp::Band, hit, same_ep);
            self.fb.brif(hit, have, &[cd, cl], refresh, &[]);
        }
        self.fb.seal_block(refresh);
        self.fb.switch_to_block(refresh);
        self.fb.mark_cold();
        let gv = self.i32c(get as i64);
        let r = self
            .call(Helper::DvView, &[self.frame, recv, gv])
            .expect("DvView returns a flag");
        let data = self.fb.load(PTR_MEM, self.frame, FRAME_TA_DATA);
        let len = self.fb.load(PTR_MEM, self.frame, FRAME_TA_LEN);
        self.fb.def_var(t.ok, r);
        self.fb.def_var(t.obj, gc);
        self.fb.def_var(t.epoch, ep);
        self.fb.def_var(t.data, data);
        self.fb.def_var(t.len, len);
        let z = self.i32c(0);
        let none = self.fb.icmp(IntCC::Eq, r, z);
        self.fb.brif(none, slow, &[], have, &[data, len]);
        self.fb.seal_block(have);
        self.fb.switch_to_block(have);

        // An integer offset with the element inside the view (a negative one wraps above).
        let es = kind.elsize() as i64;
        let i = self.to_index(off);
        let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
        let exact = self.fb.fcmp(FloatCC::Eq, back, off);
        let esc = self.ptrc(es);
        let fits = self.fb.icmp(IntCC::Uge, hl, esc);
        let lim = self.fb.binary(BinaryOp::Isub, hl, esc);
        let inb = self.fb.icmp(IntCC::Ule, i, lim);
        let ok = self.fb.binary(BinaryOp::Band, exact, fits);
        let ok = self.fb.binary(BinaryOp::Band, ok, inb);
        let go = self.fb.create_block();
        self.fb.brif(ok, go, &[], slow, &[]);
        self.fb.seal_block(go);
        self.fb.switch_to_block(go);
        let at = self.fb.binary(BinaryOp::Iadd, hd, i);
        use crate::value::TaKind as K;
        let bytes = es as u32;
        match val {
            None => {
                let x = match kind {
                    K::I8 => {
                        let x = self.fb.load(MemKind::I32S8, at, 0);
                        self.fb.convert(ConvOp::FromSint, Type::F64, x)
                    }
                    K::U8 => {
                        let x = self.fb.load(MemKind::I32U8, at, 0);
                        self.fb.convert(ConvOp::FromSint, Type::F64, x)
                    }
                    K::I16 | K::U16 => {
                        let x = self.fb.load(MemKind::I32U16, at, 0);
                        let x = self.dv_order(x, 2, little);
                        let x = if kind == K::I16 {
                            self.fb.unary(UnaryOp::Sext16, x)
                        } else {
                            x
                        };
                        self.fb.convert(ConvOp::FromSint, Type::F64, x)
                    }
                    K::I32 => {
                        let x = self.fb.load(MemKind::I32, at, 0);
                        let x = self.dv_order(x, 4, little);
                        self.fb.convert(ConvOp::FromSint, Type::F64, x)
                    }
                    K::U32 => {
                        let x = self.fb.load(MemKind::I32, at, 0);
                        let x = self.dv_order(x, 4, little);
                        let x = self.fb.convert(ConvOp::Uext, Type::I64, x);
                        self.fb.convert(ConvOp::FromSint, Type::F64, x)
                    }
                    K::F32 => {
                        let x = self.fb.load(MemKind::I32, at, 0);
                        let x = self.dv_order(x, 4, little);
                        let x = self.fb.convert(ConvOp::Bitcast, Type::F32, x);
                        self.fb.convert(ConvOp::Promote, Type::F64, x)
                    }
                    _ => {
                        let x = self.fb.load(MemKind::I64, at, 0);
                        let x = self.dv_order(x, 8, little);
                        self.fb.convert(ConvOp::Bitcast, Type::F64, x)
                    }
                };
                if !borrowed {
                    self.drop_at(base);
                }
                match param {
                    Some(_) => self.fb.jump(join, &[x]),
                    None => {
                        self.store_entry(base, Entry::Num(x));
                        self.fb.jump(join, &[]);
                    }
                }
            }
            Some(v) => {
                match kind {
                    K::F32 => {
                        let x = self.fb.convert(ConvOp::Demote, Type::F32, v);
                        let x = self.fb.convert(ConvOp::Bitcast, Type::I32, x);
                        let x = self.dv_order(x, 4, little);
                        self.fb.store(MemKind::I32, at, x, 0);
                    }
                    K::F64 => {
                        let x = self.fb.convert(ConvOp::Bitcast, Type::I64, v);
                        let x = self.dv_order(x, 8, little);
                        self.fb.store(MemKind::I64, at, x, 0);
                    }
                    _ => {
                        let x = self.to_int32_fast(v);
                        let x = self.dv_order(x, bytes, little);
                        let mk = match bytes {
                            1 => MemKind::I32U8,
                            2 => MemKind::I32U16,
                            _ => MemKind::I32,
                        };
                        self.fb.store(mk, at, x, 0);
                    }
                }
                // The result is `undefined` (a borrowed receiver's entry holds nothing live).
                if borrowed {
                    self.set_stack_tag(base, TAG_UNDEFINED);
                } else {
                    self.drop_at(base);
                }
                self.fb.jump(join, &[]);
            }
        }

        // The call.
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        self.stack = pre.clone();
        self.box_from(base);
        let (gv, bv, av) = (
            self.i32c(get as i64),
            self.i32c(base as i64),
            self.i32c(argc as i64),
        );
        let cv = self.ptrc(cell as i64);
        self.set_call_site(pc);
        let st = self.call_js(Helper::CollMethod, &[self.frame, gv, bv, av, cv]);
        let below = self.stack[..base].to_vec();
        self.throw_if(st, pc, &below, base);
        self.stack.truncate(base);
        self.stack.push(Entry::Boxed);
        self.slow_to_join(pc, base, want, join);

        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = pre[..base].to_vec();
        self.stack.push(match param {
            Some(p) => Entry::Num(p),
            None => Entry::Boxed,
        });
        Ok(())
    }

    // ---- Array.prototype.push ----------------------------------------------------------------

    /// The `GetMethod(push)` of an inline push site: [`Helper::ArrPushGuard`] proves the
    /// receiver a plain Array reading the intrinsic push, else the code exits before the site
    /// (the interpreter makes the call; the site is remembered). Pushes the placeholder callee.
    fn arr_begin(&mut self, pc: usize) -> Result<(), String> {
        let d = self.stack.len();
        let st = self.stack.clone();
        if st.last() != Some(&Entry::Boxed) {
            let pcv = self.i32c(pc as i64);
            self.call(Helper::SiteFailed, &[self.frame, pcv]);
            let yes = self.i32c(1);
            self.exit_if(yes, pc, EXIT_RESUME, &st, d);
        } else {
            let var = *self
                .push_vars
                .get(&pc)
                .ok_or_else(|| format!("no guard for the push site at {pc}"))?;
            let recv = self.sptr(d - 1);
            let tag = self.fb.load(MemKind::I32U8, recv, 0);
            let obj_tag = self.i32c(TAG_OBJ as i64);
            let is_obj = self.fb.icmp(IntCC::Eq, tag, obj_tag);
            let payload = self.fb.load(PTR_MEM, recv, VALUE_PAYLOAD);
            let known = self.fb.use_var(var);
            let same = self.fb.icmp(IntCC::Eq, payload, known);
            let fast = self.fb.binary(BinaryOp::Band, is_obj, same);
            let check = self.fb.create_block();
            let cont = self.fb.create_block();
            self.fb.brif(fast, cont, &[], check, &[]);
            self.fb.seal_block(check);
            self.fb.switch_to_block(check);
            let pcv = self.i32c(pc as i64);
            let g = self.call_status(Helper::ArrPushGuard, &[self.frame, pcv, recv]);
            let zero = self.i32c(0);
            let bad = self.fb.icmp(IntCC::Eq, g, zero);
            self.exit_if(bad, pc, EXIT_RESUME, &st, d);
            self.fb.def_var(var, payload);
            self.fb.jump(cont, &[]);
            self.fb.seal_block(cont);
            self.fb.switch_to_block(cont);
        }
        self.set_stack_tag(d, TAG_UNDEFINED);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    /// The `CallWithThis(1)` of an inline push site: [`Helper::ArrPush`] appends (or runs the
    /// builtin when the dense append doesn't apply) and leaves the new length in the receiver's
    /// slot.
    fn arr_call(&mut self, pc: usize) -> Result<(), String> {
        let d = self.stack.len();
        if d < 3 {
            return Err(format!("push site stack at {pc}"));
        }
        self.box_from(d - 1);
        let (recv, arg) = (self.sptr(d - 3), self.sptr(d - 1));
        self.set_call_site(pc);
        let st = self.call_status(Helper::ArrPush, &[self.frame, recv, arg]);
        let below = self.stack[..d - 3].to_vec();
        let one = self.i32c(STATUS_THROW as i64);
        let threw = self.fb.icmp(IntCC::Eq, st, one);
        self.exit_if(threw, pc, EXIT_THROW, &below, d - 3);
        // The native append ran no JS: only element views of the (grown) array are stale.
        let slow = self.i32c(helpers::STATUS_OK_SLOW as i64);
        let ran = self.fb.icmp(IntCC::Eq, st, slow);
        let inv = self.fb.create_block();
        let fast = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(ran, inv, &[], fast, &[]);
        self.fb.seal_block(inv);
        self.fb.switch_to_block(inv);
        self.invalidate_js();
        self.fb.jump(cont, &[]);
        self.fb.seal_block(fast);
        self.fb.switch_to_block(fast);
        self.invalidate_elems();
        self.fb.jump(cont, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        self.stack.truncate(d - 3);
        self.stack.push(Entry::Boxed);
        Ok(())
    }

    // ---- bounds-check elimination ------------------------------------------------------------

    /// The in-bounds fact for `src[i]` when the element read at `pc` takes its key from
    /// `LoadLocal(i)` right before it in the same block.
    fn idx_fact_at(&self, pc: usize, src: Src) -> Option<(Src, u16)> {
        if pc == 0 || self.is_leader(pc) {
            return None;
        }
        match self.ops[pc - 1] {
            Op::LoadLocal(i) if self.idx_vars.contains_key(&(src, i)) => Some((src, i)),
            _ => None,
        }
    }

    /// At a `JumpIfNotCmp(Lt)` of `LoadLocal(i)` against `<a>.length` (see [`plan`]): record
    /// whether `i` is an integer index inside `a`'s element-storage view.
    fn set_idx_fact(&mut self, pc: usize) {
        let d = self.stack.len();
        if pc < self.header + 2 || self.is_leader(pc) || self.is_leader(pc - 1) {
            return;
        }
        let at = |q: usize| {
            if q >= self.header {
                Some(self.ops[q])
            } else {
                None
            }
        };
        let fact = match (self.ops[pc - 1], self.ops[pc - 2]) {
            (Op::GetPropLocal(s, ..), Op::LoadLocal(i)) => Some((Src::Slot(s), i)),
            (Op::GetProp(..), obj) if !self.is_leader(pc - 2) => {
                let src = match obj {
                    Op::LoadLocal(s) => Some(Src::Slot(s)),
                    Op::LoadName(n, _) if self.plan.name_ref.contains(&(pc - 2)) => {
                        Some(Src::Name(n))
                    }
                    Op::LoadCap(n) => Some(Src::Cap(n)),
                    _ => None,
                };
                match (src, pc.checked_sub(3).and_then(at)) {
                    (Some(src), Some(Op::LoadLocal(i))) => Some((src, i)),
                    _ => None,
                }
            }
            _ => None,
        };
        let Some((src, i)) = fact else { return };
        let (Some(&var), Some(&a)) = (self.idx_vars.get(&(src, i)), self.arr_vars.get(&src)) else {
            return;
        };
        let Entry::Num(x) = self.stack[d - 2] else {
            return;
        };
        let kind = self.fb.use_var(a.kind);
        let count = self.fb.use_var(a.count);
        let ii = self.to_index(x);
        let back = self.fb.convert(ConvOp::FromSint, Type::F64, ii);
        let exact = self.fb.fcmp(FloatCC::Eq, back, x);
        let inb = self.fb.icmp(IntCC::Ult, ii, count);
        let zero = self.i32c(0);
        let has = self.fb.icmp(IntCC::Ne, kind, zero);
        let ok = self.fb.binary(BinaryOp::Band, exact, inb);
        let ok = self.fb.binary(BinaryOp::Band, ok, has);
        self.fb.def_var(var, ok);
    }

    fn store_local(&mut self, pc: usize, s: usize) {
        let d = self.stack.len();
        let e = self.stack[d - 1];
        match (self.kinds[s], e) {
            (Kind::Int32, Entry::Num(x)) => {
                let x = self.int32_or_exit(x, pc);
                self.fb.def_var(self.vars[s].expect("SSA slot"), x);
            }
            (Kind::Num, Entry::Num(x)) | (Kind::Bool, Entry::Bool(x)) => {
                self.fb.def_var(self.vars[s].expect("SSA slot"), x);
            }
            (Kind::Num | Kind::Int32 | Kind::Bool, Entry::Boxed | Entry::Ref(..)) => {
                // Guard the value keeps the slot's kind; otherwise the interpreter stores it
                // (and the next entry guard fails, recompiling for the new kind).
                let (tag, num) = match self.kinds[s] {
                    Kind::Num | Kind::Int32 => (TAG_NUM, true),
                    _ => (TAG_BOOL, false),
                };
                let p = match e {
                    Entry::Ref(p, _) => p,
                    _ => self.sptr(d - 1),
                };
                let t = self.fb.load(MemKind::I32U8, p, 0);
                let want = self.i32c(tag as i64);
                let bad = self.fb.icmp(IntCC::Ne, t, want);
                let snap = self.stack.clone();
                self.exit_if(bad, pc, EXIT_RESUME, &snap, d);
                let x = if num {
                    self.fb.load(MemKind::F64, p, VALUE_PAYLOAD)
                } else {
                    self.fb.load(MemKind::I32U8, p, VALUE_BOOL)
                };
                let x = if self.kinds[s] == Kind::Int32 {
                    self.int32_or_exit(x, pc)
                } else {
                    x
                };
                self.fb.def_var(self.vars[s].expect("SSA slot"), x);
            }
            (Kind::Num | Kind::Int32 | Kind::Bool, _) => {
                self.exit_now(pc);
                return;
            }
            (Kind::Boxed, Entry::Num(x)) => {
                let sc = self.i32c(s as i64);
                self.call(Helper::StoreLocalNum, &[self.frame, sc, x]);
            }
            (Kind::Boxed, _) => {
                self.store_entry(d - 1, e);
                self.move_to_slot(s, d - 1);
            }
        }
        self.clear_tdz(s);
        self.stack.pop();
    }

    /// Move the value at `frame.stack[d]` (left `undefined`) into Boxed slot `s`, releasing the
    /// slot's old value inline (see [`Tr::drop_mem`]).
    fn move_to_slot(&mut self, s: usize, d: usize) {
        let off = s as i32 * VALUE_SIZE;
        let sl = self.slots;
        self.drop_mem(sl, off);
        let so = self.soff(d);
        let sp = self.stackp;
        self.copy_value(sp, so, sl, off);
        self.set_stack_tag(d, TAG_UNDEFINED);
    }

    fn update_local(&mut self, pc: usize, s: usize, k: UpdKind) {
        let inc = matches!(k, UpdKind::PreInc | UpdKind::PostInc | UpdKind::IncDiscard);
        let (old, new) = match self.kinds[s] {
            Kind::Int32 => {
                self.tdz_guard(s, pc);
                let var = self.vars[s].expect("SSA slot");
                let old = self.fb.use_var(var);
                let one = self.i32c(1);
                let op = if inc {
                    CheckedOp::IaddOv
                } else {
                    CheckedOp::IsubOv
                };
                let (new, bad) = self.fb.checked_binary(op, old, one);
                let snap = self.stack.clone();
                self.exit_if(bad, pc, EXIT_RESUME, &snap, snap.len());
                self.fb.def_var(var, new);
                let old = self.fb.convert(ConvOp::FromSint, Type::F64, old);
                let new = self.fb.convert(ConvOp::FromSint, Type::F64, new);
                (old, new)
            }
            Kind::Num => {
                self.tdz_guard(s, pc);
                let var = self.vars[s].expect("SSA slot");
                let old = self.fb.use_var(var);
                let one = self.fb.f64const(1.0);
                let new = if inc {
                    self.fb.binary(BinaryOp::Fadd, old, one)
                } else {
                    self.fb.binary(BinaryOp::Fsub, old, one)
                };
                self.fb.def_var(var, new);
                (old, new)
            }
            // `true++` turns the slot into a Number: let the interpreter change its kind.
            Kind::Bool => {
                self.exit_now(pc);
                return;
            }
            // A Boxed slot currently holding a Number updates in place (a Number needs no drop).
            Kind::Boxed => {
                let off = s as i32 * VALUE_SIZE;
                let tag = self.fb.load(MemKind::I32U8, self.slots, off);
                let four = self.i32c(TAG_NUM as i64);
                let bad = self.fb.icmp(IntCC::Ne, tag, four);
                let snap = self.stack.clone();
                self.exit_if(bad, pc, EXIT_RESUME, &snap, snap.len());
                let old = self.fb.load(MemKind::F64, self.slots, off + VALUE_PAYLOAD);
                let one = self.fb.f64const(1.0);
                let new = if inc {
                    self.fb.binary(BinaryOp::Fadd, old, one)
                } else {
                    self.fb.binary(BinaryOp::Fsub, old, one)
                };
                self.fb
                    .store(MemKind::F64, self.slots, new, off + VALUE_PAYLOAD);
                (old, new)
            }
        };
        match k {
            UpdKind::PreInc | UpdKind::PreDec => self.stack.push(Entry::Num(new)),
            UpdKind::PostInc | UpdKind::PostDec => self.stack.push(Entry::Num(old)),
            UpdKind::IncDiscard | UpdKind::DecDiscard => {}
        }
    }

    /// Saturating conversion plus round trip avoids undefined conversions on guard failure.
    fn int32_parts(&mut self, x: V) -> (V, V) {
        if let Some(parts) = self.int32_sum_parts(x) {
            return parts;
        }
        self.int32_parts_raw(x)
    }

    fn int32_parts_raw(&mut self, x: V) -> (V, V) {
        let i = self.fb.convert(ConvOp::ToSintSat, Type::I32, x);
        let f = self.fb.convert(ConvOp::FromSint, Type::F64, i);
        let inexact = self.fb.fcmp(FloatCC::Ne, x, f);
        let bits = self.fb.convert(ConvOp::Bitcast, Type::I64, x);
        let negzero = self.i64c(i64::MIN);
        let negzero = self.fb.icmp(IntCC::Eq, bits, negzero);
        let bad = self.fb.binary(BinaryOp::Bor, inexact, negzero);
        (i, bad)
    }

    fn int32_or_exit(&mut self, x: V, pc: usize) -> V {
        if let Some(i) = self.int32_of(x) {
            return i;
        }
        let (i, bad) = self.int32_parts(x);
        let snap = self.stack.clone();
        self.exit_if(bad, pc, EXIT_RESUME, &snap, snap.len());
        i
    }

    fn opnd_static_i32(&self, o: Opnd) -> bool {
        match o {
            Opnd::Slot(s) => self.kinds[s as usize] == Kind::Int32,
            Opnd::Const(k) => {
                matches!(self.chunk.consts[k as usize], Value::Num(n) if Kind::int32(n).is_some())
            }
        }
    }

    fn opnd_i32(&mut self, o: Opnd, pc: usize) -> Option<V> {
        match o {
            Opnd::Slot(s) if self.kinds[s as usize] == Kind::Int32 => {
                self.tdz_guard(s as usize, pc);
                Some(self.fb.use_var(self.vars[s as usize].expect("SSA slot")))
            }
            Opnd::Const(k) => match self.chunk.consts[k as usize] {
                Value::Num(n) => Kind::int32(n).map(|i| self.i32c(i as i64)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The destination remains Int32 only while JS would produce an exact I32 Number.
    fn i32_arith(&mut self, kind: ArithKind, x: V, y: V, pc: usize) -> V {
        let snap = self.stack.clone();
        let d = snap.len();
        let zero = self.i32c(0);
        let r = match kind {
            ArithKind::Add | ArithKind::Sub | ArithKind::Mul => {
                let op = match kind {
                    ArithKind::Add => CheckedOp::IaddOv,
                    ArithKind::Sub => CheckedOp::IsubOv,
                    _ => CheckedOp::ImulOv,
                };
                let (r, overflow) = self.fb.checked_binary(op, x, y);
                self.exit_if(overflow, pc, EXIT_RESUME, &snap, d);
                if kind == ArithKind::Mul {
                    let signs = self.fb.binary(BinaryOp::Bxor, x, y);
                    let negative = self.fb.icmp(IntCC::Slt, signs, zero);
                    let is_zero = self.fb.icmp(IntCC::Eq, r, zero);
                    let negzero = self.fb.binary(BinaryOp::Band, negative, is_zero);
                    self.exit_if(negzero, pc, EXIT_RESUME, &snap, d);
                }
                r
            }
            ArithKind::Div | ArithKind::Mod => {
                let by_zero = self.fb.icmp(IntCC::Eq, y, zero);
                self.exit_if(by_zero, pc, EXIT_RESUME, &snap, d);
                let min = self.i32c(i32::MIN as i64);
                let minus_one = self.i32c(-1);
                let min = self.fb.icmp(IntCC::Eq, x, min);
                let minus_one = self.fb.icmp(IntCC::Eq, y, minus_one);
                let overflow = self.fb.binary(BinaryOp::Band, min, minus_one);
                self.exit_if(overflow, pc, EXIT_RESUME, &snap, d);
                let rem = self.fb.binary(BinaryOp::Srem, x, y);
                if kind == ArithKind::Div {
                    let fractional = self.fb.icmp(IntCC::Ne, rem, zero);
                    self.exit_if(fractional, pc, EXIT_RESUME, &snap, d);
                    let is_zero = self.fb.icmp(IntCC::Eq, x, zero);
                    let negative = self.fb.icmp(IntCC::Slt, y, zero);
                    let negzero = self.fb.binary(BinaryOp::Band, is_zero, negative);
                    self.exit_if(negzero, pc, EXIT_RESUME, &snap, d);
                    self.fb.binary(BinaryOp::Sdiv, x, y)
                } else {
                    let is_zero = self.fb.icmp(IntCC::Eq, rem, zero);
                    let negative = self.fb.icmp(IntCC::Slt, x, zero);
                    let negzero = self.fb.binary(BinaryOp::Band, is_zero, negative);
                    self.exit_if(negzero, pc, EXIT_RESUME, &snap, d);
                    rem
                }
            }
            _ => {
                let op = match kind {
                    ArithKind::BitAnd => BinaryOp::Band,
                    ArithKind::BitOr => BinaryOp::Bor,
                    ArithKind::BitXor => BinaryOp::Bxor,
                    ArithKind::Shl => BinaryOp::Ishl,
                    ArithKind::Shr => BinaryOp::Sshr,
                    ArithKind::UShr => BinaryOp::Ushr,
                    _ => unreachable!(),
                };
                let r = self.fb.binary(op, x, y);
                if kind == ArithKind::UShr {
                    let unsigned = self.fb.icmp(IntCC::Slt, r, zero);
                    self.exit_if(unsigned, pc, EXIT_RESUME, &snap, d);
                }
                r
            }
        };
        r
    }

    /// A fused-op operand's F64 when it is statically a Number (an SSA numeric slot — after its
    /// TDZ guard — or a Number constant).
    fn opnd_num(&mut self, o: Opnd, pc: usize) -> Option<V> {
        match o {
            Opnd::Slot(s) if self.kinds[s as usize].is_num() => {
                self.tdz_guard(s as usize, pc);
                let var = self.vars[s as usize].expect("SSA slot");
                let v = self.fb.use_var(var);
                Some(if self.kinds[s as usize] == Kind::Int32 {
                    self.fb.convert(ConvOp::FromSint, Type::F64, v)
                } else {
                    v
                })
            }
            Opnd::Const(k) => match self.chunk.consts[k as usize] {
                Value::Num(n) => Some(self.fb.f64const(n)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether [`Tr::quick_num`] can read `o`: a Number SSA slot or constant, or an in-memory
    /// slot (checked at run time).
    fn quick_num_ok(&self, o: Opnd) -> bool {
        match o {
            Opnd::Slot(s) => self.kinds[s as usize].is_num() || self.vars[s as usize].is_none(),
            Opnd::Const(k) => matches!(self.chunk.consts[k as usize], Value::Num(_)),
        }
    }

    /// `o` as a Number, to `miss` when an in-memory slot holds anything else (a TDZ slot
    /// included).
    fn quick_num(&mut self, o: Opnd, pc: usize, miss: Block) -> V {
        if let Some(x) = self.opnd_num(o, pc) {
            return x;
        }
        let Opnd::Slot(s) = o else {
            unreachable!("quick_num_ok admitted a non-Number constant")
        };
        let p = self.slot_ptr(s as usize);
        let t = self.fb.load(MemKind::I32U8, p, 0);
        let four = self.i32c(TAG_NUM as i64);
        let is = self.fb.icmp(IntCC::Eq, t, four);
        self.guard_to(is, miss);
        self.fb.load(MemKind::F64, p, VALUE_PAYLOAD)
    }

    fn opnd_static_num(&self, o: Opnd) -> bool {
        match o {
            Opnd::Slot(s) => self.kinds[s as usize].is_num(),
            Opnd::Const(k) => matches!(self.chunk.consts[k as usize], Value::Num(_)),
        }
    }

    /// Materialize fused-op operands `a`, `b` as owned values at scratch `d`, `d + 1` (the
    /// stack depth is `d`), in the interpreter's order: TDZ errors for `a` before `b`.
    fn opnds_to_scratch(&mut self, pc: usize, a: Opnd, b: Opnd) {
        let d = self.stack.len();
        // SSA TDZ guards exit before anything is cloned (nothing to drop on that exit); the
        // interpreter then raises whichever error comes first.
        for o in [a, b] {
            if let Opnd::Slot(s) = o {
                if self.vars[s as usize].is_some() {
                    self.tdz_guard(s as usize, pc);
                }
            }
        }
        for (i, o) in [a, b].into_iter().enumerate() {
            let at = d + i;
            match o {
                Opnd::Slot(s) if self.vars[s as usize].is_some() => {
                    let e = self.ssa_entry(s as usize);
                    self.store_entry(at, e);
                }
                Opnd::Slot(s) => {
                    let p = self.sptr(at);
                    let sc = self.i32c(s as i64);
                    let st = self.call_status(Helper::LoadLocal, &[self.frame, sc, p]);
                    let snap = self.stack.clone();
                    // A throw loading `b` leaves `a`'s clone at `d` live: include it.
                    self.throw_if(st, pc, &snap, at);
                }
                Opnd::Const(k) => match self.chunk.consts[k as usize] {
                    Value::Num(n) => {
                        let x = self.fb.f64const(n);
                        self.store_entry(at, Entry::Num(x));
                    }
                    _ => {
                        let dst = self.sptr(at);
                        let src = self.const_ptr(k as usize);
                        self.call(Helper::Clone, &[dst, src]);
                    }
                },
            }
        }
    }

    /// `ArithLL` / `ArithLK`: `slots[dst] = a <kind> b`.
    fn arith_local(
        &mut self,
        pc: usize,
        kind: ArithKind,
        dst: usize,
        a: Opnd,
        b: Opnd,
    ) -> Result<(), String> {
        if self.kinds[dst] == Kind::Int32 && self.opnd_static_i32(a) && self.opnd_static_i32(b) {
            let x = self.opnd_i32(a, pc).expect("static Int32");
            let y = self.opnd_i32(b, pc).expect("static Int32");
            let r = self.i32_arith(kind, x, y, pc);
            self.fb.def_var(self.vars[dst].expect("SSA slot"), r);
            self.clear_tdz(dst);
            return Ok(());
        }
        if self.opnd_static_num(a) && self.opnd_static_num(b) {
            if self.kinds[dst] == Kind::Bool {
                self.exit_now(pc);
                return Ok(());
            }
            let x = self.opnd_num(a, pc).expect("static Num");
            let y = self.opnd_num(b, pc).expect("static Num");
            let r = self.num_arith(kind, x, y)?;
            match self.kinds[dst] {
                Kind::Int32 => {
                    let r = self.int32_or_exit(r, pc);
                    self.fb.def_var(self.vars[dst].expect("SSA slot"), r);
                    self.clear_tdz(dst);
                }
                Kind::Num => {
                    self.fb.def_var(self.vars[dst].expect("SSA slot"), r);
                    self.clear_tdz(dst);
                }
                _ => {
                    let sc = self.i32c(dst as i64);
                    self.call(Helper::StoreLocalNum, &[self.frame, sc, r]);
                }
            }
            return Ok(());
        }
        // A Boxed (in-memory) destination with both operands Numbers at run time: the op
        // inline, its Number stored over the slot's trivially droppable old value.
        let quick = if self.kinds[dst] == Kind::Boxed
            && self.vars[dst].is_none()
            && matches!(
                kind,
                ArithKind::Add | ArithKind::Sub | ArithKind::Mul | ArithKind::Div
            )
            && self.quick_num_ok(a)
            && self.quick_num_ok(b)
        {
            let slow = self.fb.create_block();
            let x = self.quick_num(a, pc, slow);
            let y = self.quick_num(b, pc, slow);
            let p = self.slot_ptr(dst);
            let t = self.fb.load(MemKind::I32U8, p, 0);
            let four = self.i32c(TAG_NUM as i64);
            let trivial = self.fb.icmp(IntCC::Ule, t, four);
            self.guard_to(trivial, slow);
            let r = self.num_arith(kind, x, y)?;
            self.fb.store(MemKind::I32U8, p, four, 0);
            self.fb.store(MemKind::F64, p, r, VALUE_PAYLOAD);
            let done = self.fb.create_block();
            self.fb.jump(done, &[]);
            self.fb.seal_block(slow);
            self.fb.switch_to_block(slow);
            Some(done)
        } else {
            None
        };
        let d = self.stack.len();
        // `s += y` on a string local: append in place (the slot's string is uniquely owned
        // when only the local holds it) instead of copying it into the generic `+`.
        let append = matches!((kind, a), (ArithKind::Add, Opnd::Slot(s)) if s as usize == dst)
            && !matches!(b, Opnd::Slot(s) if s as usize == dst)
            && self.kinds[dst] == Kind::Boxed
            && self.vars[dst].is_none();
        let done = if append {
            let yp = match b {
                Opnd::Const(k) => self.const_ptr(k as usize),
                Opnd::Slot(s) if self.vars[s as usize].is_none() => self.slot_ptr(s as usize),
                Opnd::Slot(s) => {
                    self.tdz_guard(s as usize, pc);
                    let e = self.ssa_entry(s as usize);
                    self.store_entry(d + 1, e);
                    self.sptr(d + 1)
                }
            };
            let dv = self.i32c(dst as i64);
            let r = self
                .call(Helper::AppendLocal, &[self.frame, dv, yp])
                .expect("AppendLocal returns a flag");
            let z = self.i32c(0);
            let hit = self.fb.icmp(IntCC::Ne, r, z);
            let done = self.fb.create_block();
            let gen = self.fb.create_block();
            self.fb.brif(hit, done, &[], gen, &[]);
            self.fb.seal_block(gen);
            self.fb.switch_to_block(gen);
            Some(done)
        } else {
            None
        };
        self.opnds_to_scratch(pc, a, b);
        let code = self.i32c(bin_code(&arith_op(kind))? as i64);
        let (pa, pb, pr) = (self.sptr(d), self.sptr(d + 1), self.sptr(d + 2));
        let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pb, pr]);
        let snap = self.stack.clone();
        self.throw_or_ran_js(st, pc, &snap, d);
        match self.kinds[dst] {
            Kind::Boxed => {
                let sc = self.i32c(dst as i64);
                self.call(Helper::StoreLocal, &[self.frame, sc, pr]);
                if let Some(done) = done {
                    self.fb.jump(done, &[]);
                    self.fb.seal_block(done);
                    self.fb.switch_to_block(done);
                }
                if let Some(q) = quick {
                    self.fb.jump(q, &[]);
                    self.fb.seal_block(q);
                    self.fb.switch_to_block(q);
                }
            }
            k => {
                // The op ran; a result of another kind goes into the slot and the interpreter
                // continues after the op.
                let tag = if k.is_num() { TAG_NUM } else { TAG_BOOL };
                let t = self.stack_tag(d + 2);
                let want = self.i32c(tag as i64);
                let bad = self.fb.icmp(IntCC::Ne, t, want);
                let ex = self.fb.create_block();
                let cont = self.fb.create_block();
                self.fb.brif(bad, ex, &[], cont, &[]);
                self.fb.seal_block(ex);
                self.fb.switch_to_block(ex);
                self.emit_exit(pc + 1, EXIT_RESUME, &snap, d, Some((dst, d + 2)));
                self.fb.seal_block(cont);
                self.fb.switch_to_block(cont);
                let x = if k.is_num() {
                    self.stack_num(d + 2)
                } else {
                    self.stack_bool(d + 2)
                };
                let x = if k == Kind::Int32 {
                    let (i, bad) = self.int32_parts(x);
                    let ex = self.fb.create_block();
                    let cont = self.fb.create_block();
                    self.fb.brif(bad, ex, &[], cont, &[]);
                    self.fb.seal_block(ex);
                    self.fb.switch_to_block(ex);
                    self.emit_exit(pc + 1, EXIT_RESUME, &snap, d, Some((dst, d + 2)));
                    self.fb.seal_block(cont);
                    self.fb.switch_to_block(cont);
                    i
                } else {
                    x
                };
                self.fb.def_var(self.vars[dst].expect("SSA slot"), x);
                self.clear_tdz(dst);
            }
        }
        Ok(())
    }

    /// `JumpIfNotCmpLL` / `JumpIfNotCmpLK`.
    fn cmp_local(
        &mut self,
        pc: usize,
        kind: CmpKind,
        a: Opnd,
        b: Opnd,
        target: usize,
    ) -> Result<(), String> {
        let cond = if self.opnd_static_i32(a) && self.opnd_static_i32(b) {
            let x = self.opnd_i32(a, pc).expect("static Int32");
            let y = self.opnd_i32(b, pc).expect("static Int32");
            let cc = match kind {
                CmpKind::Lt => IntCC::Slt,
                CmpKind::Gt => IntCC::Sgt,
                CmpKind::Le => IntCC::Sle,
                CmpKind::Ge => IntCC::Sge,
                CmpKind::EqEq | CmpKind::StrictEq => IntCC::Eq,
                CmpKind::NotEq | CmpKind::StrictNotEq => IntCC::Ne,
            };
            self.fb.icmp(cc, x, y)
        } else if self.opnd_static_num(a) && self.opnd_static_num(b) {
            let x = self.opnd_num(a, pc).expect("static Num");
            let y = self.opnd_num(b, pc).expect("static Num");
            self.fb.fcmp(fcc(kind), x, y)
        } else if let (Some(neg), Some(pa), Some(pb)) = (
            match kind {
                CmpKind::StrictEq => Some(false),
                CmpKind::StrictNotEq => Some(true),
                _ => None,
            },
            self.opnd_ptr(a),
            self.opnd_ptr(b),
        ) {
            // `===` of memory operands, compared in place (no clones).
            let r = self.str_eq_ref(pa, pb);
            let two = self.i32c(2);
            let tdz = self.fb.icmp(IntCC::Eq, r, two);
            let join = self.fb.create_block();
            let res = self.fb.append_block_param(join, Type::I32);
            let gen = self.fb.create_block();
            let fast = self.fb.create_block();
            self.fb.brif(tdz, gen, &[], fast, &[]);
            self.fb.seal_block(fast);
            self.fb.switch_to_block(fast);
            let r = if neg {
                let one = self.i32c(1);
                self.fb.binary(BinaryOp::Bxor, r, one)
            } else {
                r
            };
            self.fb.jump(join, &[r]);
            self.fb.seal_block(gen);
            self.fb.switch_to_block(gen);
            let d = self.stack.len();
            self.opnds_to_scratch(pc, a, b);
            let (pa, pb) = (self.sptr(d), self.sptr(d + 1));
            let r = self.strict_cmp(kind, d, pa, pb).expect("strict kind");
            self.fb.jump(join, &[r]);
            self.fb.seal_block(join);
            self.fb.switch_to_block(join);
            res
        } else if let (Some(neg), Some(p)) = (
            match kind {
                CmpKind::EqEq => Some(false),
                CmpKind::NotEq => Some(true),
                _ => None,
            },
            if self.opnd_nullish(b) {
                self.opnd_ptr(a)
            } else if self.opnd_nullish(a) {
                self.opnd_ptr(b)
            } else {
                None
            },
        ) {
            // `x == null` / `x != null` of a memory operand, decided by its tag in place.
            let join = self.fb.create_block();
            let res = self.fb.append_block_param(join, Type::I32);
            let slow = self.fb.create_block();
            self.nullish_inline(p, neg, None, join, slow);
            self.fb.seal_block(slow);
            self.fb.switch_to_block(slow);
            self.fb.mark_cold();
            let d = self.stack.len();
            self.opnds_to_scratch(pc, a, b);
            let (pa, pb) = (self.sptr(d), self.sptr(d + 1));
            let code = self.i32c(bin_code(&cmp_op(kind))? as i64);
            let pr = self.sptr(d + 2);
            let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pb, pr]);
            let snap = self.stack.clone();
            self.throw_or_ran_js(st, pc, &snap, d);
            let t = self.call_status(Helper::ToBoolean, &[self.frame, pr]);
            self.fb.jump(join, &[t]);
            self.fb.seal_block(join);
            self.fb.switch_to_block(join);
            res
        } else {
            let d = self.stack.len();
            self.opnds_to_scratch(pc, a, b);
            let (pa, pb) = (self.sptr(d), self.sptr(d + 1));
            match self.strict_cmp(kind, d, pa, pb) {
                Some(r) => r,
                None => {
                    let code = self.i32c(bin_code(&cmp_op(kind))? as i64);
                    let pr = self.sptr(d + 2);
                    let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pb, pr]);
                    let snap = self.stack.clone();
                    self.throw_or_ran_js(st, pc, &snap, d);
                    self.call_status(Helper::ToBoolean, &[self.frame, pr])
                }
            }
        };
        self.branch(pc, cond, pc + 1, target)
    }

    /// The truth of `a <kind> b` for the top two stack entries, popping them.
    fn cmp_stack(&mut self, pc: usize, kind: CmpKind) -> Result<V, String> {
        let d = self.stack.len();
        let (a, b) = (self.stack[d - 2], self.stack[d - 1]);
        if let Some((neg, idx)) = self.nullish_operand(pc, kind) {
            let (p, drop_idx) = match self.stack[idx] {
                Entry::Ref(p, _) => (p, None),
                Entry::Boxed => (self.sptr(idx), Some(idx)),
                Entry::Num(_) | Entry::Bool(_) => {
                    self.stack.truncate(d - 2);
                    return Ok(self.i32c(neg as i64));
                }
            };
            let join = self.fb.create_block();
            let r = self.fb.append_block_param(join, Type::I32);
            let slow = self.fb.create_block();
            self.nullish_inline(p, neg, drop_idx, join, slow);
            self.fb.seal_block(slow);
            self.fb.switch_to_block(slow);
            self.fb.mark_cold();
            let t = self.cmp_slow(pc, kind)?;
            self.fb.jump(join, &[t]);
            self.fb.seal_block(join);
            self.fb.switch_to_block(join);
            self.stack.truncate(d - 2);
            return Ok(r);
        }
        let r = match (a, b) {
            (Entry::Num(x), Entry::Num(y)) => self.fb.fcmp(fcc(kind), x, y),
            (Entry::Bool(x), Entry::Bool(y)) if is_eq_kind(kind) => {
                let cc = if matches!(kind, CmpKind::EqEq | CmpKind::StrictEq) {
                    IntCC::Eq
                } else {
                    IntCC::Ne
                };
                self.fb.icmp(cc, x, y)
            }
            (
                Entry::Num(_) | Entry::Boxed | Entry::Ref(..),
                Entry::Num(_) | Entry::Boxed | Entry::Ref(..),
            ) => {
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let r = self.fb.append_block_param(join, Type::I32);
                let x = self.num_or_slow(a, d - 2, slow);
                let y = self.num_or_slow(b, d - 1, slow);
                let c = self.fb.fcmp(fcc(kind), x, y);
                self.fb.jump(join, &[c]);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                let t = self.cmp_slow(pc, kind)?;
                self.fb.jump(join, &[t]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                r
            }
            _ => self.cmp_slow(pc, kind)?,
        };
        self.stack.truncate(d - 2);
        Ok(r)
    }

    /// `Binary` + `ToBoolean` on the top two entries (the stack itself is left for the caller).
    fn cmp_slow(&mut self, pc: usize, kind: CmpKind) -> Result<V, String> {
        let d = self.stack.len();
        self.box_from(d - 2);
        let (pa, pb) = (self.sptr(d - 2), self.sptr(d - 1));
        if let Some(r) = self.strict_cmp(kind, d - 2, pa, pb) {
            self.stack.truncate(d - 2);
            self.stack.extend([Entry::Boxed, Entry::Boxed]);
            return Ok(r);
        }
        let loose = match kind {
            CmpKind::EqEq => Some(false),
            CmpKind::NotEq => Some(true),
            _ => None,
        };
        // Loose equality of two values of one type is strict equality (no conversions).
        let (join, res) = match loose {
            Some(neg) => {
                let join = self.fb.create_block();
                let res = self.fb.append_block_param(join, Type::I32);
                let ta = self.fb.load(MemKind::I32U8, pa, 0);
                let tb = self.fb.load(MemKind::I32U8, pb, 0);
                let same = self.fb.icmp(IntCC::Eq, ta, tb);
                let e = self.i32c(TAG_EMPTY as i64);
                let real = self.fb.icmp(IntCC::Ne, ta, e);
                let ok = self.fb.binary(BinaryOp::Band, same, real);
                let (b_same, b_gen) = (self.fb.create_block(), self.fb.create_block());
                self.fb.brif(ok, b_same, &[], b_gen, &[]);
                self.fb.seal_block(b_same);
                self.fb.seal_block(b_gen);
                self.fb.switch_to_block(b_same);
                let sk = if neg {
                    CmpKind::StrictNotEq
                } else {
                    CmpKind::StrictEq
                };
                let r = self.strict_cmp(sk, d - 2, pa, pb).expect("strict kind");
                self.fb.jump(join, &[r]);
                self.fb.switch_to_block(b_gen);
                self.fb.mark_cold();
                (Some(join), Some(res))
            }
            None => (None, None),
        };
        let code = self.i32c(bin_code(&cmp_op(kind))? as i64);
        let pr = self.sptr(d);
        let st = self.call_status(Helper::Binary, &[self.frame, code, pa, pb, pr]);
        let snap = self.stack[..d - 2].to_vec();
        self.throw_or_ran_js(st, pc, &snap, d - 2);
        let t = self.call_status(Helper::ToBoolean, &[self.frame, pr]);
        Ok(match (join, res) {
            (Some(join), Some(res)) => {
                self.fb.jump(join, &[t]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                res
            }
            _ => t,
        })
    }

    /// `typeof v === "<kind>"` (negated when `neg`) for the Boxed or Ref entry on top, decided
    /// by the tag inline for every primitive (and, for `"undefined"`, an object with `ic_plain`
    /// set, which is not `[[IsHTMLDDA]]`); other objects (and a TDZ marker) through `Helper::TypeofIs`. Consumes
    /// the entry and returns the result; the caller records it as `Entry::Bool`.
    fn typeof_is(&mut self, kind: crate::bytecode::TypeofKind, neg: bool) -> V {
        use crate::bytecode::TypeofKind as K;
        let d = self.stack.len();
        let (p, owned) = match self.stack[d - 1] {
            Entry::Ref(p, _) => (p, false),
            _ => (self.sptr(d - 1), true),
        };
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        let slow = self.fb.create_block();
        let empty = self.i32c(TAG_EMPTY as i64);
        let objt = self.i32c(TAG_OBJ as i64);
        let not_empty = self.fb.icmp(IntCC::Ne, tag, empty);
        let prim_kind = matches!(
            kind,
            K::Boolean | K::Number | K::BigInt | K::String | K::Symbol
        );
        let dec = if prim_kind {
            not_empty
        } else {
            let not_obj = self.fb.icmp(IntCC::Ne, tag, objt);
            self.fb.binary(BinaryOp::Band, not_empty, not_obj)
        };
        let want = match kind {
            K::Boolean => Some(TAG_BOOL),
            K::Number => Some(TAG_NUM),
            K::BigInt => Some(TAG_BIGINT),
            K::String => Some(TAG_STR),
            K::Symbol => Some(TAG_SYM),
            K::Undefined => Some(TAG_UNDEFINED),
            K::Object => Some(TAG_NULL),
            K::Function => None,
        };
        let r = match want {
            Some(t) => {
                let c = self.i32c(t as i64);
                self.fb
                    .icmp(if neg { IntCC::Ne } else { IntCC::Eq }, tag, c)
            }
            None => self.i32c(neg as i64),
        };
        let (b_fast, n1) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(dec, b_fast, &[], n1, &[]);
        self.fb.seal_block(b_fast);
        self.fb.seal_block(n1);
        self.fb.switch_to_block(b_fast);
        if owned {
            self.drop_at(d - 1);
        }
        self.fb.jump(join, &[r]);
        self.fb.switch_to_block(n1);
        match (kind, layout::ic_plain_offset()) {
            (K::Undefined, Some(off)) => {
                let iso = self.fb.icmp(IntCC::Eq, tag, objt);
                let (b_obj, b_plain) = (self.fb.create_block(), self.fb.create_block());
                self.fb.brif(iso, b_obj, &[], slow, &[]);
                self.fb.seal_block(b_obj);
                self.fb.switch_to_block(b_obj);
                let gc = self.fb.load(PTR_MEM, p, VALUE_PAYLOAD);
                let plain = self.fb.load(MemKind::I32U8, gc, off);
                self.fb.brif(plain, b_plain, &[], slow, &[]);
                self.fb.seal_block(b_plain);
                self.fb.switch_to_block(b_plain);
                if owned {
                    self.drop_at(d - 1);
                }
                let no = self.i32c(neg as i64);
                self.fb.jump(join, &[no]);
            }
            _ => {
                self.fb.jump(slow, &[]);
            }
        }
        self.fb.seal_block(slow);
        self.fb.switch_to_block(slow);
        let kc = self.i32c(kind as i64);
        let b = self
            .call(Helper::TypeofIs, &[self.frame, p, kc])
            .expect("TypeofIs returns a flag");
        let b = if neg {
            let one = self.i32c(1);
            self.fb.binary(BinaryOp::Bxor, b, one)
        } else {
            b
        };
        if owned {
            self.drop_at(d - 1);
        }
        self.fb.jump(join, &[b]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        res
    }

    /// For a loose `==` / `!=` at `pc` whose operand pushed right before it, or right before
    /// the other operand, is the constant `null` / `undefined`: the negation flag and the stack
    /// index of the other operand.
    fn nullish_operand(&self, pc: usize, kind: CmpKind) -> Option<(bool, usize)> {
        let neg = match kind {
            CmpKind::EqEq => false,
            CmpKind::NotEq => true,
            _ => return None,
        };
        let nullish_at = |q: usize| match self.ops[q] {
            Op::Undef => true,
            Op::Const(k) => self.opnd_nullish(Opnd::Const(k)),
            _ => false,
        };
        let d = self.stack.len();
        let idx = if pc >= 1 && !self.is_leader(pc - 1) && nullish_at(pc - 1) {
            d - 2
        } else if pc >= 2
            && !self.is_leader(pc - 1)
            && !self.is_leader(pc - 2)
            && self.chunk.jit_stack_effect(pc - 1) == Some((0, 1))
            && nullish_at(pc - 2)
        {
            d - 1
        } else {
            return None;
        };
        Some((neg, idx))
    }

    /// Whether operand `o` is the constant `null` or `undefined`.
    fn opnd_nullish(&self, o: Opnd) -> bool {
        matches!(o, Opnd::Const(k)
            if matches!(self.chunk.consts.get(k as usize), Some(Value::Null | Value::Undefined)))
    }

    /// `v == null` for the `Value` at `p`, inline (negated when `neg`): jumps to `join` (an I32
    /// block parameter) with the result for `undefined`, `null`, the primitives and an object
    /// with `ic_plain` set, or to `slow` (a TDZ marker, or an object that might be
    /// `[[IsHTMLDDA]]`). When `drop_idx` names the stack entry at `p`, the value is released on
    /// the inline paths. Seals the blocks it creates, not `join` / `slow`.
    fn nullish_inline(
        &mut self,
        p: V,
        neg: bool,
        drop_idx: Option<usize>,
        join: Block,
        slow: Block,
    ) {
        let tag = self.fb.load(MemKind::I32U8, p, 0);
        let yes = self.i32c(!neg as i64);
        let no = self.i32c(neg as i64);
        let u = self.i32c(TAG_UNDEFINED as i64);
        let nl = self.i32c(TAG_NULL as i64);
        let isu = self.fb.icmp(IntCC::Eq, tag, u);
        let isl = self.fb.icmp(IntCC::Eq, tag, nl);
        let nullish = self.fb.binary(BinaryOp::Bor, isu, isl);
        let n1 = self.fb.create_block();
        self.fb.brif(nullish, join, &[yes], n1, &[]);
        self.fb.seal_block(n1);
        self.fb.switch_to_block(n1);
        // Booleans, Numbers, BigInts, Strings, Symbols (tags 3..=7) are never loosely null.
        let lo = self.i32c(TAG_BOOL as i64);
        let hi = self.i32c(TAG_SYM as i64);
        let ge = self.fb.icmp(IntCC::Uge, tag, lo);
        let le = self.fb.icmp(IntCC::Ule, tag, hi);
        let prim = self.fb.binary(BinaryOp::Band, ge, le);
        let (b_prim, n2) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(prim, b_prim, &[], n2, &[]);
        self.fb.seal_block(b_prim);
        self.fb.seal_block(n2);
        self.fb.switch_to_block(b_prim);
        if let Some(i) = drop_idx {
            self.drop_at(i);
            self.set_stack_tag(i, TAG_UNDEFINED);
        }
        self.fb.jump(join, &[no]);
        self.fb.switch_to_block(n2);
        match layout::ic_plain_offset() {
            Some(off) => {
                let o = self.i32c(TAG_OBJ as i64);
                let iso = self.fb.icmp(IntCC::Eq, tag, o);
                let (b_obj, b_plain) = (self.fb.create_block(), self.fb.create_block());
                self.fb.brif(iso, b_obj, &[], slow, &[]);
                self.fb.seal_block(b_obj);
                self.fb.switch_to_block(b_obj);
                let gc = self.fb.load(PTR_MEM, p, VALUE_PAYLOAD);
                let plain = self.fb.load(MemKind::I32U8, gc, off);
                self.fb.brif(plain, b_plain, &[], slow, &[]);
                self.fb.seal_block(b_plain);
                self.fb.switch_to_block(b_plain);
                if let Some(i) = drop_idx {
                    self.drop_at(i);
                    self.set_stack_tag(i, TAG_UNDEFINED);
                }
                self.fb.jump(join, &[no]);
            }
            None => {
                self.fb.jump(slow, &[]);
            }
        }
    }

    /// The address of a fused local op's operand when it lives in memory (a constant, or a
    /// slot the translator keeps in the frame).
    fn opnd_ptr(&mut self, o: Opnd) -> Option<V> {
        match o {
            Opnd::Const(k) => Some(self.const_ptr(k as usize)),
            Opnd::Slot(s)
                if self.vars[s as usize].is_none() && self.kinds[s as usize] == Kind::Boxed =>
            {
                Some(self.slot_ptr(s as usize))
            }
            Opnd::Slot(_) => None,
        }
    }

    /// [`Helper::StrictEqRef`] of the borrowed values at `pa` / `pb` (0 / 1, or 2 for a TDZ
    /// marker), deciding two Strings inline when it can: the same string, different byte
    /// lengths, or one byte each.
    fn str_eq_ref(&mut self, pa: V, pb: V) -> V {
        let join = self.fb.create_block();
        let r = self.fb.append_block_param(join, Type::I32);
        let call = self.fb.create_block();
        self.str_eq_inline(pa, pb, join, call);
        self.fb.seal_block(call);
        self.fb.switch_to_block(call);
        let v = self
            .call(Helper::StrictEqRef, &[self.frame, pa, pb])
            .expect("StrictEqRef returns a flag");
        self.fb.jump(join, &[v]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        r
    }

    /// Decide `===` of the values at `pa` / `pb` inline when both are Strings and it can: the
    /// same string, different byte lengths, or one byte each. Jumps to `decided` (an I32 block
    /// parameter: the truth) or to `undecided`; neither block is sealed here.
    fn str_eq_inline(&mut self, pa: V, pb: V, decided: Block, undecided: Block) {
        let (join, call) = (decided, undecided);
        let strs = self.fb.create_block();
        let ta = self.fb.load(MemKind::I32U8, pa, 0);
        let tb = self.fb.load(MemKind::I32U8, pb, 0);
        let st = self.i32c(TAG_STR as i64);
        let a_str = self.fb.icmp(IntCC::Eq, ta, st);
        let b_str = self.fb.icmp(IntCC::Eq, tb, st);
        let both = self.fb.binary(BinaryOp::Band, a_str, b_str);
        self.fb.brif(both, strs, &[], call, &[]);
        self.fb.seal_block(strs);
        self.fb.switch_to_block(strs);
        let ha = self.fb.load(PTR_MEM, pa, VALUE_PAYLOAD);
        let hb = self.fb.load(PTR_MEM, pb, VALUE_PAYLOAD);
        let one = self.i32c(1);
        let zero = self.i32c(0);
        let same = self.fb.icmp(IntCC::Eq, ha, hb);
        let lens = self.fb.create_block();
        self.fb.brif(same, join, &[one], lens, &[]);
        self.fb.seal_block(lens);
        self.fb.switch_to_block(lens);
        let len_off = crate::lstr::LSTR_LEN_OFFSET as i32;
        let la = self.fb.load(MemKind::I32, ha, len_off);
        let lb = self.fb.load(MemKind::I32, hb, len_off);
        let differ = self.fb.icmp(IntCC::Ne, la, lb);
        let short = self.fb.create_block();
        self.fb.brif(differ, join, &[zero], short, &[]);
        self.fb.seal_block(short);
        self.fb.switch_to_block(short);
        let is_one = self.fb.icmp(IntCC::Eq, la, one);
        let bytes = self.fb.create_block();
        self.fb.brif(is_one, bytes, &[], call, &[]);
        self.fb.seal_block(bytes);
        self.fb.switch_to_block(bytes);
        let data = crate::lstr::LSTR_DATA_OFFSET as i32;
        let ba = self.fb.load(MemKind::I32U8, ha, data);
        let bb = self.fb.load(MemKind::I32U8, hb, data);
        let eq = self.fb.icmp(IntCC::Eq, ba, bb);
        self.fb.jump(join, &[eq]);
    }

    /// `===` / `!==` of the owned values at `pa` / `pb` (`frame.stack[da]` and `[da + 1]`,
    /// consumed) as an I32 truth value —
    /// never runs JS or throws; `None` for the other comparisons.
    fn strict_cmp(&mut self, kind: CmpKind, da: usize, pa: V, pb: V) -> Option<V> {
        let neg = match kind {
            CmpKind::StrictEq => false,
            CmpKind::StrictNotEq => true,
            _ => return None,
        };
        let join = self.fb.create_block();
        let r = self.fb.append_block_param(join, Type::I32);
        let decided = self.fb.create_block();
        let t = self.fb.append_block_param(decided, Type::I32);
        let call = self.fb.create_block();
        self.str_eq_inline(pa, pb, decided, call);
        self.fb.seal_block(decided);
        self.fb.switch_to_block(decided);
        self.drop_at(da);
        self.drop_at(da + 1);
        self.fb.jump(join, &[t]);
        self.fb.seal_block(call);
        self.fb.switch_to_block(call);
        let v = self
            .call(Helper::StrictEq, &[self.frame, pa, pb])
            .expect("StrictEq returns a flag");
        self.fb.jump(join, &[v]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        Some(if neg {
            let one = self.i32c(1);
            self.fb.binary(BinaryOp::Bxor, r, one)
        } else {
            r
        })
    }

    /// Stack arithmetic and comparisons.
    fn binop(&mut self, pc: usize, op: Op) -> Result<(), String> {
        let d = self.stack.len();
        let (a, b) = (self.stack[d - 2], self.stack[d - 1]);
        let arith = ArithKind::of(&op);
        let cmp = cmp_of(&op);
        // Computes the result from two F64s.
        let compute = |tr: &mut Self, x: V, y: V| -> Result<Entry, String> {
            Ok(match (arith, cmp) {
                (Some(k), _) => Entry::Num(tr.num_arith(k, x, y)?),
                (_, Some(k)) => Entry::Bool(tr.fb.fcmp(fcc(k), x, y)),
                _ => unreachable!("binop called on {op:?}"),
            })
        };
        match (a, b) {
            (Entry::Num(x), Entry::Num(y)) => {
                self.stack.truncate(d - 2);
                let r = compute(self, x, y)?;
                self.stack.push(r);
            }
            (Entry::Bool(x), Entry::Bool(y)) if cmp.is_some_and(is_eq_kind) => {
                let cc = if matches!(op, Op::EqEq | Op::StrictEq) {
                    IntCC::Eq
                } else {
                    IntCC::Ne
                };
                let r = self.fb.icmp(cc, x, y);
                self.stack.truncate(d - 2);
                self.stack.push(Entry::Bool(r));
            }
            // A Boolean operand is ToNumber'd to 0/1 by arithmetic, relational and loose-equality
            // operators alike (strict equality never equates it with a Number).
            (Entry::Num(_) | Entry::Bool(_), Entry::Num(_) | Entry::Bool(_))
                if !matches!(op, Op::StrictEq | Op::StrictNotEq) =>
            {
                let num = |tr: &mut Self, e: Entry| match e {
                    Entry::Num(x) => x,
                    Entry::Bool(x) => tr.fb.convert(ConvOp::FromSint, Type::F64, x),
                    _ => unreachable!("Num or Bool"),
                };
                let (x, y) = (num(self, a), num(self, b));
                self.stack.truncate(d - 2);
                let r = compute(self, x, y)?;
                self.stack.push(r);
            }
            // A Boxed operand that holds a Number at run time still takes the inline path; the
            // result then lives in memory (Boxed) so both paths agree on the entry's kind.
            (
                Entry::Num(_) | Entry::Boxed | Entry::Ref(..),
                Entry::Num(_) | Entry::Boxed | Entry::Ref(..),
            ) => {
                // Ops whose result is a Number unless an operand is a BigInt: the join takes it
                // unboxed (the slow path exits on the rare other result), so later ops see a Num.
                let numeric = matches!(
                    op,
                    Op::Sub
                        | Op::Mul
                        | Op::Div
                        | Op::Mod
                        | Op::BitAnd
                        | Op::BitOr
                        | Op::BitXor
                        | Op::Shl
                        | Op::Shr
                        | Op::UShr
                );
                if numeric {
                    let pre = self.stack.clone();
                    let slow = self.fb.create_block();
                    let join = self.fb.create_block();
                    let param = self.fb.append_block_param(join, Type::F64);
                    let x = self.num_or_slow(a, d - 2, slow);
                    let y = self.num_or_slow(b, d - 1, slow);
                    let Entry::Num(r) = compute(self, x, y)? else {
                        unreachable!("arithmetic yields a Number")
                    };
                    self.fb.jump(join, &[r]);
                    self.fb.seal_block(slow);
                    self.fb.switch_to_block(slow);
                    self.stack = pre.clone();
                    self.generic(pc);
                    self.slow_to_join(pc, d - 2, true, join);
                    self.fb.seal_block(join);
                    self.fb.switch_to_block(join);
                    self.stack = pre[..d - 2].to_vec();
                    self.stack.push(Entry::Num(param));
                    return Ok(());
                }
                // Relational and equality operators always produce a Boolean: decided inline
                // where the tags allow (Numbers, `x == null`, same-type equality), else through
                // `Helper::Binary`.
                if let Some(kind) = cmp {
                    let r = self.cmp_stack(pc, kind)?;
                    self.stack.push(Entry::Bool(r));
                    return Ok(());
                }
                let pre = self.stack.clone();
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let x = self.num_or_slow(a, d - 2, slow);
                let y = self.num_or_slow(b, d - 1, slow);
                let r = compute(self, x, y)?;
                // Both operands are trivially droppable here (tag 4 or unboxed).
                self.store_entry(d - 2, r);
                self.fb.jump(join, &[]);
                self.fb.seal_block(slow);
                self.fb.switch_to_block(slow);
                self.stack = pre.clone();
                // Two strings concatenate in a helper before the generic op.
                if op == Op::Add && !matches!(a, Entry::Num(_)) && !matches!(b, Entry::Num(_)) {
                    self.box_from(d - 2);
                    let (base, nv) = (self.sptr(d - 2), self.i32c(2));
                    let r = self
                        .call(Helper::ConcatStr, &[self.frame, base, nv])
                        .expect("ConcatStr returns a flag");
                    self.hit_or_generic(pc, r);
                } else {
                    self.generic(pc);
                }
                self.fb.jump(join, &[]);
                self.fb.seal_block(join);
                self.fb.switch_to_block(join);
                self.stack = pre[..d - 2].to_vec();
                self.stack.push(Entry::Boxed);
            }
            _ => match cmp {
                Some(kind) => {
                    let r = self.cmp_stack(pc, kind)?;
                    self.stack.push(Entry::Bool(r));
                }
                None => self.generic(pc),
            },
        }
        Ok(())
    }

    // ---- elements and properties -------------------------------------------------------------

    /// After a fast path's hit block jumped to `join` and the slow path left a Boxed result at
    /// `at`: forward it to `join` (as F64 when `want`, exiting after the op otherwise).
    fn slow_to_join(&mut self, pc: usize, at: usize, want: bool, join: Block) {
        self.slow_to_join_as(pc, at, want, false, join);
    }

    /// [`Tr::slow_to_join`] where `join` takes an I32 (`int`): a result that is not an exact
    /// int32 exits after the op.
    fn slow_to_join_as(&mut self, pc: usize, at: usize, want: bool, int: bool, join: Block) {
        if want {
            self.num_exits.push(pc + 1);
            let post = self.stack.clone();
            let tag = self.stack_tag(at);
            let four = self.i32c(TAG_NUM as i64);
            let bad = self.fb.icmp(IntCC::Ne, tag, four);
            self.exit_if(bad, pc + 1, EXIT_RESUME, &post, post.len());
            let f = self.stack_num(at);
            if int {
                let (i, bad) = self.int32_parts(f);
                self.exit_if(bad, pc + 1, EXIT_RESUME, &post, post.len());
                self.fb.jump(join, &[i]);
            } else {
                self.fb.jump(join, &[f]);
            }
        } else {
            self.fb.jump(join, &[]);
        }
    }

    /// The I32 of F64 `x` when it is an exact int32, else to `miss`.
    fn int_or_miss(&mut self, x: V, miss: Block) -> V {
        if let Some(i) = self.int32_of(x) {
            return i;
        }
        let (i, bad) = self.int32_parts(x);
        let ok = self.fb.create_block();
        self.fb.brif(bad, miss, &[], ok, &[]);
        self.fb.seal_block(ok);
        self.fb.switch_to_block(ok);
        i
    }

    /// `obj[key]` with the result at stack index `at`. `drop`: the stack index of a consumed
    /// Boxed receiver.
    #[allow(clippy::too_many_arguments)]
    fn elem_read(
        &mut self,
        pc: usize,
        obj: V,
        key: V,
        drop: Option<usize>,
        at: usize,
        want: bool,
        slow: Slow,
        fact: Option<(Src, u16)>,
        src: Option<Src>,
    ) {
        let ta_first = self.ta_first(src) || helpers::ta_hot(self.chunk, pc);
        // A typed array of an int32 element kind at a Number-consuming site: the result joins
        // as an I32 (so consumers see an exact integer); anything else leaves to the slow path.
        let ikind = want && ta_first && {
            use helpers::ta_code as tc;
            let k = match src {
                Some(Src::Slot(s)) => self.ta_kinds.get(s as usize).copied().unwrap_or(0),
                _ if self.ta_vars.contains_key(&pc) => helpers::ta_site_kind(self.chunk, pc),
                _ => 0,
            };
            matches!(k, tc::I8 | tc::U8 | tc::U8C | tc::I16 | tc::U16 | tc::I32)
        };
        let pre = self.stack.clone();
        let miss = self.fb.create_block();
        let join = self.fb.create_block();
        let param_ty = if ikind { Type::I32 } else { Type::F64 };
        let param = want.then(|| self.fb.append_block_param(join, param_ty));
        let fact = fact.and_then(|k| Some((*self.idx_vars.get(&k)?, *self.arr_vars.get(&k.0)?)));
        if let Some((ok_var, a)) = fact {
            // `key` is an integer inside the array's element-storage view: load it directly.
            let ok = self.fb.use_var(ok_var);
            let fast = self.fb.create_block();
            let checked = self.fb.create_block();
            self.fb.brif(ok, fast, &[], checked, &[]);
            self.fb.seal_block(fast);
            self.fb.switch_to_block(fast);
            let kind = self.fb.use_var(a.kind);
            let base = self.fb.use_var(a.base);
            let ii = self.to_index(key);
            let x = layout::view_elem_num(&mut self.fb, kind, base, ii, checked);
            self.seal_current();
            let x = if ikind {
                self.int_or_miss(x, checked)
            } else {
                x
            };
            if let Some(i) = drop {
                self.drop_at(i);
            }
            if want {
                self.fb.jump(join, &[x]);
            } else {
                self.store_entry(at, Entry::Num(x));
                self.fb.jump(join, &[]);
            }
            self.fb.seal_block(checked);
            self.fb.switch_to_block(checked);
        } else if let Some(a) = src
            .and_then(|k| self.arr_vars.get(&k).copied())
            .filter(|_| drop.is_none() && !ta_first)
        {
            // A tracked array: its element-storage view (refreshed here when stale) serves the
            // read; a key outside it, a hole or a non-Number takes the ordinary path.
            let checked = self.fb.create_block();
            let have = self.fb.create_block();
            let refresh = self.fb.create_block();
            let kind = self.fb.use_var(a.kind);
            let zero = self.i32c(0);
            let valid = self.fb.icmp(IntCC::Ne, kind, zero);
            self.fb.brif(valid, have, &[], refresh, &[]);
            self.fb.seal_block(refresh);
            self.fb.switch_to_block(refresh);
            self.fb.mark_cold();
            let len = layout::length(&mut self.fb, obj, checked);
            self.seal_current();
            let (k, base, count) = layout::array_view(&mut self.fb, obj);
            self.fb.def_var(a.kind, k);
            self.fb.def_var(a.base, base);
            self.fb.def_var(a.count, count);
            self.fb.def_var(a.len, len);
            let zero = self.i32c(0);
            let some = self.fb.icmp(IntCC::Ne, k, zero);
            self.fb.brif(some, have, &[], checked, &[]);
            self.fb.seal_block(have);
            self.fb.switch_to_block(have);
            let kind = self.fb.use_var(a.kind);
            let base = self.fb.use_var(a.base);
            let count = self.fb.use_var(a.count);
            let ii = match self.int32_of(key) {
                Some(x) if PTR == Type::I64 => self.fb.convert(ConvOp::Sext, PTR, x),
                Some(x) => x,
                None => {
                    let i = self.to_index(key);
                    let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                    let exact = self.fb.fcmp(FloatCC::Eq, back, key);
                    let go = self.fb.create_block();
                    self.fb.brif(exact, go, &[], checked, &[]);
                    self.fb.seal_block(go);
                    self.fb.switch_to_block(go);
                    i
                }
            };
            let inb = self.fb.icmp(IntCC::Ult, ii, count);
            let fast = self.fb.create_block();
            self.fb.brif(inb, fast, &[], checked, &[]);
            self.fb.seal_block(fast);
            self.fb.switch_to_block(fast);
            let x = layout::view_elem_num(&mut self.fb, kind, base, ii, checked);
            self.seal_current();
            if want {
                self.fb.jump(join, &[x]);
            } else {
                self.store_entry(at, Entry::Num(x));
                self.fb.jump(join, &[]);
            }
            self.fb.seal_block(checked);
            self.fb.switch_to_block(checked);
        }
        // The typed-array path (`ic_plain` clear, which every ordinary path requires set) goes
        // first when the receiver is one now, else after the ordinary path missed.
        let slow_b = if ta_first {
            miss
        } else {
            self.fb.create_block()
        };
        if ta_first {
            let ord = self.fb.create_block();
            if let Some(x) = self.ta_access(pc, obj, key, None, ord, slow_b, src, ikind) {
                self.read_hit(drop, want, at, join, x);
            }
            self.fb.seal_block(ord);
            self.fb.switch_to_block(ord);
            self.stack = pre.clone();
        }
        // A Boxed result: one lookup decodes any element kind (a Number lookup first would repeat
        // the walk for every non-number element).
        let word_first = !want
            && matches!(slow, Slow::Generic)
            && matches!(
                self.ops[pc],
                Op::GetElem | Op::GetElemLocal(_) | Op::GetMethodElem
            );
        if word_first {
            let bits = layout::elem_get_word(&mut self.fb, obj, key, miss);
            self.word_hit(bits, drop.as_slice(), at, join, miss);
        } else {
            let x = layout::elem_get_num(&mut self.fb, obj, key, miss);
            self.seal_current();
            let x = if ikind {
                self.int_or_miss(x, miss)
            } else {
                x
            };
            self.read_hit(drop, want, at, join, x);
        }
        if !ta_first {
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
            self.fb.mark_cold();
            self.stack = pre.clone();
            if let Some(x) = self.ta_access(pc, obj, key, None, slow_b, slow_b, src, false) {
                self.read_hit(drop, want, at, join, x);
            }
        }
        self.fb.seal_block(slow_b);
        self.fb.switch_to_block(slow_b);
        self.fb.mark_cold();
        self.stack = pre.clone();
        // Non-number elements (a string's characters, boxed array elements) through the
        // interpreter's fast paths before the generic op.
        if !want
            && matches!(slow, Slow::Generic)
            && matches!(
                self.ops[pc],
                Op::GetElem | Op::GetElemLocal(_) | Op::GetMethodElem
            )
        {
            // An object element, inline: a retained handle word.
            let helper_b = self.fb.create_block();
            if word_first {
                self.fb.jump(helper_b, &[]);
            } else {
                let bits = layout::elem_get_word(&mut self.fb, obj, key, helper_b);
                let (is_obj, is_str, w) = layout::word_counted(&mut self.fb, bits);
                let rc_so = layout::rc_strong_offset();
                let counted = match rc_so {
                    Some(_) => self.fb.binary(BinaryOp::Bor, is_obj, is_str),
                    None => is_obj,
                };
                let obj_b = self.fb.create_block();
                self.fb.brif(counted, obj_b, &[], helper_b, &[]);
                self.fb.seal_block(obj_b);
                self.fb.switch_to_block(obj_b);
                let gc = if PTR == Type::I64 {
                    w
                } else {
                    self.fb.convert(ConvOp::Wrap, PTR, w)
                };
                let so = rc_so.unwrap_or(crate::value::GC_STRONG_OFFSET as i32);
                self.retain_inline(gc, so);
                if let Some(i) = drop {
                    self.drop_at(i);
                }
                let o = self.soff(at);
                let to = self.i32c(TAG_OBJ as i64);
                let ts = self.i32c(TAG_STR as i64);
                let t = self.fb.select(is_obj, to, ts);
                self.fb.store(MemKind::I32U8, self.stackp, t, o);
                self.fb.store(PTR_MEM, self.stackp, gc, o + VALUE_PAYLOAD);
                self.fb.jump(join, &[]);
            }
            self.fb.seal_block(helper_b);
            self.fb.switch_to_block(helper_b);
            let dst = self.sptr(at);
            let cv = self.i32c(drop.is_some() as i64);
            let r = self
                .call(Helper::ElemGet, &[self.frame, obj, key, dst, cv])
                .expect("ElemGet returns a flag");
            let z = self.i32c(0);
            let hit = self.fb.icmp(IntCC::Ne, r, z);
            let gen = self.fb.create_block();
            self.fb.brif(hit, join, &[], gen, &[]);
            self.fb.seal_block(gen);
            self.fb.switch_to_block(gen);
        }
        if self.slow_path(pc, slow) {
            self.slow_to_join_as(pc, at, want, ikind, join);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = pre[..at].to_vec();
        self.stack.push(match param {
            Some(p) if ikind => Entry::Num(self.fb.convert(ConvOp::FromSint, Type::F64, p)),
            Some(p) => Entry::Num(p),
            None => Entry::Boxed,
        });
    }

    /// `obj[key]` for the String key at `kp` into stack index `at`: an own data property found
    /// through the interpreter's memo inline ([`layout::str_key_word`]), else
    /// [`Helper::ElemGetStr`], else the generic op. `own_obj` / `own_key`: the stack indices of
    /// a consumed (Boxed) receiver and key, released on the native paths.
    fn elem_get_str(
        &mut self,
        pc: usize,
        obj: V,
        kp: V,
        own_obj: Option<usize>,
        own_key: Option<usize>,
        at: usize,
    ) {
        let join = self.fb.create_block();
        let miss = self.fb.create_block();
        let interp = self.fb.load(PTR_MEM, self.frame, FRAME_INTERP);
        let bits = layout::str_key_word(&mut self.fb, interp, obj, kp, miss);
        let drops: Vec<usize> = own_key.into_iter().chain(own_obj).collect();
        self.word_hit(bits, &drops, at, join, miss);
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        let consume = own_obj.map_or(0, |_| 1) | own_key.map_or(0, |_| 2);
        let dst = self.sptr(at);
        let cv = self.i32c(consume);
        let r = self
            .call(Helper::ElemGetStr, &[self.frame, obj, kp, dst, cv])
            .expect("ElemGetStr returns a flag");
        let z = self.i32c(0);
        let hit = self.fb.icmp(IntCC::Ne, r, z);
        let gen = self.fb.create_block();
        self.fb.brif(hit, join, &[], gen, &[]);
        self.fb.seal_block(gen);
        self.fb.switch_to_block(gen);
        self.generic(pc);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
    }

    /// Store the element word `bits` as the Boxed result at stack index `at` (retaining an object
    /// or a string inline), releasing the consumed entries `drops`, and jump to `join`; a BigInt
    /// or a Symbol goes to `miss`. Seals the blocks it creates (and the current one).
    fn word_hit(&mut self, bits: V, drops: &[usize], at: usize, join: Block, miss: Block) {
        let (tag, payload, is_ref) = layout::word_value(&mut self.fb, bits, miss);
        self.seal_current();
        let (refb, plain) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(is_ref, refb, &[], plain, &[]);
        self.fb.seal_block(refb);
        self.fb.seal_block(plain);
        self.fb.switch_to_block(plain);
        for &i in drops {
            self.drop_at(i);
        }
        let dst = self.sptr(at);
        self.fb.store(MemKind::I32U8, dst, tag, 0);
        let byte = self.fb.convert(ConvOp::Wrap, Type::I32, payload);
        self.fb.store(MemKind::I32U8, dst, byte, VALUE_BOOL);
        self.fb.store(MemKind::I64, dst, payload, VALUE_PAYLOAD);
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(refb);
        let (is_obj, is_str, w) = layout::word_counted(&mut self.fb, bits);
        let rc_so = layout::rc_strong_offset();
        let counted = match rc_so {
            Some(_) => self.fb.binary(BinaryOp::Bor, is_obj, is_str),
            None => is_obj,
        };
        let obj_b = self.fb.create_block();
        self.fb.brif(counted, obj_b, &[], miss, &[]);
        self.fb.seal_block(obj_b);
        self.fb.switch_to_block(obj_b);
        let gc = if PTR == Type::I64 {
            w
        } else {
            self.fb.convert(ConvOp::Wrap, PTR, w)
        };
        let so = rc_so.unwrap_or(crate::value::GC_STRONG_OFFSET as i32);
        self.retain_inline(gc, so);
        for &i in drops {
            self.drop_at(i);
        }
        let o = self.soff(at);
        let to = self.i32c(TAG_OBJ as i64);
        let ts = self.i32c(TAG_STR as i64);
        let t = self.fb.select(is_obj, to, ts);
        self.fb.store(MemKind::I32U8, self.stackp, t, o);
        self.fb.store(PTR_MEM, self.stackp, gc, o + VALUE_PAYLOAD);
        self.fb.jump(join, &[]);
    }

    /// `obj[key] = v` (`v` Num, or Boxed guarded to hold a Number); `base` is the stack index
    /// the op's result (when `keep`) lands at.
    #[allow(clippy::too_many_arguments)]
    fn elem_write(
        &mut self,
        pc: usize,
        obj: V,
        key: V,
        v: Entry,
        drop: Option<usize>,
        keep: bool,
        base: usize,
        slow: Slow,
        src: Option<Src>,
    ) {
        let ta_first = self.ta_first(src) || helpers::ta_hot(self.chunk, pc);
        let d = self.stack.len();
        let pre = self.stack.clone();
        let slow_b = self.fb.create_block();
        let join = self.fb.create_block();
        let vf = self.num_or_slow(v, d - 1, slow_b);
        let boxed = matches!(v, Entry::Boxed | Entry::Ref(..));
        // Typed arrays first or after the ordinary path (see `elem_read`).
        if ta_first {
            let ord = self.fb.create_block();
            if self
                .ta_access(pc, obj, key, Some(vf), ord, slow_b, src, false)
                .is_some()
            {
                self.write_hit(drop, keep && boxed, base, join, vf);
            }
            self.fb.seal_block(ord);
            self.fb.switch_to_block(ord);
            self.stack = pre.clone();
        }
        let miss = if ta_first {
            slow_b
        } else {
            self.fb.create_block()
        };
        layout::elem_set_num(&mut self.fb, obj, key, vf, miss);
        self.seal_current();
        self.write_hit(drop, keep && boxed, base, join, vf);
        if !ta_first {
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
            self.stack = pre.clone();
            if self
                .ta_access(pc, obj, key, Some(vf), slow_b, slow_b, src, false)
                .is_some()
            {
                self.write_hit(drop, keep && boxed, base, join, vf);
            }
        }
        self.fb.seal_block(slow_b);
        self.fb.switch_to_block(slow_b);
        self.stack = pre.clone();
        if (matches!(v, Entry::Boxed) && !keep) || matches!(v, Entry::Num(_)) {
            // An owned value (a Number is a copy): a plain overwrite, a hole fill or a dense
            // append natively.
            self.store_entry(d - 1, v);
            let vp = self.sptr(d - 1);
            let r = self
                .call(Helper::ElemSetBoxed, &[self.frame, obj, key, vp])
                .expect("ElemSetBoxed returns a flag");
            let z = self.i32c(0);
            let hit = self.fb.icmp(IntCC::Ne, r, z);
            let hit_b = self.fb.create_block();
            let gen_b = self.fb.create_block();
            self.fb.brif(hit, hit_b, &[], gen_b, &[]);
            self.fb.seal_block(hit_b);
            self.fb.seal_block(gen_b);
            self.fb.switch_to_block(hit_b);
            // The storage may have grown (an append), and the old value was released.
            self.invalidate_elems();
            if let Some(i) = drop {
                self.drop_at(i);
            }
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(gen_b);
        }
        if self.slow_path(pc, slow) {
            self.fb.jump(join, &[]);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = pre[..base].to_vec();
        if keep {
            // An unboxed value stays valid: the slow path's result is a copy of the same Number.
            self.stack.push(match v {
                Entry::Ref(..) => Entry::Boxed,
                e => e,
            });
        }
    }

    /// A String-key element store `obj[key] = v` (`v` at stack index `vi`, the topmost entry)
    /// through [`Helper::ElemSetStr`], else the generic op at `pc`; `consume` as the helper
    /// takes it. With `keep` the value is the op's result, landing at stack index `base`.
    /// Leaves the post-op stack.
    fn elem_set_str(
        &mut self,
        pc: usize,
        obj: V,
        key: V,
        consume: i64,
        base: usize,
        keep: bool,
    ) {
        let vi = self.stack.len() - 1;
        self.box_from(vi);
        let vp = self.sptr(vi);
        let dst = if keep {
            self.sptr(base)
        } else {
            self.ptrc(0)
        };
        let cv = self.i32c(consume);
        let r = self
            .call(Helper::ElemSetStr, &[self.frame, obj, key, vp, dst, cv])
            .expect("ElemSetStr returns a flag");
        let z = self.i32c(0);
        let hit = self.fb.icmp(IntCC::Ne, r, z);
        let (hit_b, gen_b, join) = (
            self.fb.create_block(),
            self.fb.create_block(),
            self.fb.create_block(),
        );
        self.fb.brif(hit, hit_b, &[], gen_b, &[]);
        self.fb.seal_block(hit_b);
        self.fb.seal_block(gen_b);
        self.fb.switch_to_block(hit_b);
        // A named property may have been overwritten without JS running.
        self.invalidate_chains();
        // A created property may have moved the receiver's entries, and a replaced object may
        // back cached facts (a global binding's array view): reset every region cache.
        let two = self.i32c(2);
        let created = self.fb.icmp(IntCC::Eq, r, two);
        let inv = self.fb.create_block();
        self.fb.brif(created, inv, &[], join, &[]);
        self.fb.seal_block(inv);
        self.fb.switch_to_block(inv);
        self.invalidate_js();
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(gen_b);
        self.generic(pc);
        self.fb.jump(join, &[]);
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack.truncate(base);
        if keep {
            self.stack.push(Entry::Boxed);
        }
    }

    /// Whether an element site whose receiver is `src` tries the typed-array path first: the
    /// receiver slot held a typed array when the region was compiled.
    fn ta_first(&self, src: Option<Src>) -> bool {
        matches!(src, Some(Src::Slot(s)) if self.ta_slots.get(s as usize).copied().unwrap_or(false))
    }

    /// An element read's fast path produced `x`: drop the consumed receiver, deliver `x`.
    fn read_hit(&mut self, drop: Option<usize>, want: bool, at: usize, join: Block, x: V) {
        if let Some(i) = drop {
            self.drop_at(i);
        }
        if want {
            self.fb.jump(join, &[x]);
        } else {
            self.store_entry(at, Entry::Num(x));
            self.fb.jump(join, &[]);
        }
    }

    /// An element write's fast path stored `vf`: drop the consumed receiver, and when `put`
    /// leave the (Boxed) value's Number as the op's result.
    fn write_hit(&mut self, drop: Option<usize>, put: bool, base: usize, join: Block, vf: V) {
        if let Some(i) = drop {
            self.drop_at(i);
        }
        if put {
            self.store_entry(base, Entry::Num(vf));
        }
        self.fb.jump(join, &[]);
    }

    /// A typed-array element access at element site `pc`: `obj[key]` (returns the F64 element)
    /// or, with `store`, `obj[key] = store` with the element kind's conversion (returns a
    /// dummy). Jumps to `other` unless `obj` is an object with `ic_plain` clear (the ordinary
    /// paths need it set), then misses to `slow` unless it is a typed array [`Helper::TaView`]
    /// accepts and `key` an integer in bounds. The view is cached per site until JS runs; the
    /// cached handle is only trusted together with `ic_plain` being clear (a freed typed
    /// array's address can only be reused without JS by an ordinary object, which has it
    /// set). Sites without a cache ([`Tr::ta_vars`]) take a fresh view every time. A receiver
    /// local that held a typed array at compile time specializes the site to that element
    /// kind (other kinds dispatch on the fresh view). Always `Some` (kept for the callers'
    /// shape).
    #[allow(clippy::too_many_arguments)]
    fn ta_access(
        &mut self,
        pc: usize,
        obj: V,
        key: V,
        store: Option<V>,
        other: Block,
        slow: Block,
        src: Option<Src>,
        int_res: bool,
    ) -> Option<V> {
        use helpers::ta_code as tc;
        let cache = self.ta_vars.get(&pc).copied();
        let want = match (src, cache) {
            (Some(Src::Slot(s)), Some(_)) => self.ta_kinds.get(s as usize).copied().unwrap_or(0),
            (_, Some(_)) => helpers::ta_site_kind(self.chunk, pc),
            _ => 0,
        };
        let gc = layout::side_table_object(&mut self.fb, obj, other);
        self.seal_current();
        // The index: an int32 key as is, else an F64 checked integral right away (negative
        // ones wrap above any length; a flag kept live across the refresh call would spill).
        let (i, exact) = match self.int32_of(key) {
            Some(x) if PTR == Type::I64 => (self.fb.convert(ConvOp::Sext, PTR, x), None),
            Some(x) => (x, None),
            None => {
                let i = self.to_index(key);
                let back = self.fb.convert(ConvOp::FromSint, Type::F64, i);
                let ok = self.fb.fcmp(FloatCC::Eq, back, key);
                let go = self.fb.create_block();
                self.fb.brif(ok, go, &[], slow, &[]);
                self.fb.seal_block(go);
                self.fb.switch_to_block(go);
                (i, None)
            }
        };
        // The generic view (any kind) and the specialized one.
        let have = self.fb.create_block();
        let hk = self.fb.append_block_param(have, Type::I32);
        let hd = self.fb.append_block_param(have, PTR);
        let hl = self.fb.append_block_param(have, PTR);
        let fast = (want != 0).then(|| {
            let b = self.fb.create_block();
            let d = self.fb.append_block_param(b, PTR);
            let l = self.fb.append_block_param(b, PTR);
            (b, d, l)
        });
        if let Some(t) = cache {
            let refresh = self.fb.create_block();
            let (ck, co, cd, cl) = (
                self.fb.use_var(t.kind),
                self.fb.use_var(t.obj),
                self.fb.use_var(t.data),
                self.fb.use_var(t.len),
            );
            // The cached handle is 0 while unset (and, specialized, for another kind).
            let hit = self.fb.icmp(IntCC::Eq, gc, co);
            match fast {
                Some((fb_, _, _)) => self.fb.brif(hit, fb_, &[cd, cl], refresh, &[]),
                None => self.fb.brif(hit, have, &[ck, cd, cl], refresh, &[]),
            }
            self.fb.seal_block(refresh);
            self.fb.switch_to_block(refresh);
            self.fb.mark_cold();
        }
        // An uncached site passes its pc: fed typed arrays often, it asks for a recompile
        // with a cache (exiting before the op). So does a cached one whose element kind is
        // unknown and that is not yet compiled typed-array first: its first view records the
        // kind, and the recompile goes typed-array first.
        let profile = cache.is_none() || (want == 0 && !helpers::ta_hot(self.chunk, pc));
        let flags = match cache {
            Some(_) if !profile => store.is_some() as i64,
            Some(_) => store.is_some() as i64 | 4 | (pc as i64) << 3,
            None => store.is_some() as i64 | 2 | (pc as i64) << 3,
        };
        let w = self.i32c(flags);
        let k = self
            .call(Helper::TaView, &[self.frame, obj, w])
            .expect("TaView returns a kind");
        if profile {
            let rc = self.i32c(tc::RECOMPILE as i64);
            let hot = self.fb.icmp(IntCC::Eq, k, rc);
            let ex = self.fb.create_block();
            let cont = self.fb.create_block();
            self.fb.brif(hot, ex, &[], cont, &[]);
            self.fb.seal_block(ex);
            self.fb.switch_to_block(ex);
            let st = self.stack.clone();
            self.emit_exit(pc, EXIT_RESUME, &st, st.len(), None);
            self.fb.seal_block(cont);
            self.fb.switch_to_block(cont);
        }
        let data = self.fb.load(PTR_MEM, self.frame, FRAME_TA_DATA);
        let len = self.fb.load(PTR_MEM, self.frame, FRAME_TA_LEN);
        let z = self.i32c(0);
        if let Some(t) = cache {
            let good = match want {
                0 => self.fb.icmp(IntCC::Ne, k, z),
                w => {
                    let wc = self.i32c(w as i64);
                    self.fb.icmp(IntCC::Eq, k, wc)
                }
            };
            let zp = self.ptrc(0);
            let co = self.fb.select(good, gc, zp);
            self.fb.def_var(t.kind, k);
            self.fb.def_var(t.obj, co);
            self.fb.def_var(t.data, data);
            self.fb.def_var(t.len, len);
            if let Some((fb_, _, _)) = fast {
                let other_kind = self.fb.create_block();
                self.fb.brif(good, fb_, &[data, len], other_kind, &[]);
                self.fb.seal_block(other_kind);
                self.fb.switch_to_block(other_kind);
            }
        }
        let none = self.fb.icmp(IntCC::Eq, k, z);
        self.fb.brif(none, slow, &[], have, &[k, data, len]);
        let done = self.fb.create_block();
        let res_ty = if int_res { Type::I32 } else { Type::F64 };
        let res = store
            .is_none()
            .then(|| self.fb.append_block_param(done, res_ty));
        // The specialized access.
        if let Some((fb_, fd, fl)) = fast {
            self.fb.seal_block(fb_);
            self.fb.switch_to_block(fb_);
            self.ta_bounds(i, exact, fl, slow);
            self.ta_elem(want, fd, i, store, done, int_res, slow);
        }
        // Any kind: dispatch on it.
        self.fb.seal_block(have);
        self.fb.switch_to_block(have);
        self.ta_bounds(i, exact, hl, slow);
        let blocks: Vec<Block> = (1..tc::END).map(|_| self.fb.create_block()).collect();
        let mut targets = vec![(slow, Vec::new())];
        targets.extend(blocks.iter().map(|&b| (b, Vec::new())));
        self.fb.br_table(hk, &targets, (slow, &[]));
        for (n, &b) in blocks.iter().enumerate() {
            self.fb.seal_block(b);
            self.fb.switch_to_block(b);
            self.ta_elem(n as u32 + 1, hd, i, store, done, int_res, slow);
        }
        self.fb.seal_block(done);
        self.fb.switch_to_block(done);
        Some(match res {
            Some(r) => r,
            None => self.fb.f64const(0.0),
        })
    }

    /// Continue when index `i` (with `exact`, whether the F64 key was integral) is below `len`;
    /// else to `slow`.
    fn ta_bounds(&mut self, i: V, exact: Option<V>, len: V, slow: Block) {
        let inb = self.fb.icmp(IntCC::Ult, i, len);
        let ok = match exact {
            Some(e) => self.fb.binary(BinaryOp::Band, e, inb),
            None => inb,
        };
        let go = self.fb.create_block();
        self.fb.brif(ok, go, &[], slow, &[]);
        self.fb.seal_block(go);
        self.fb.switch_to_block(go);
    }

    /// Element `i` of kind `code` at `data`: loaded (F64, to `done`'s parameter) or, with
    /// `store`, stored with the kind's conversion; then jumps to `done`.
    #[allow(clippy::too_many_arguments)]
    fn ta_elem(
        &mut self,
        code: u32,
        data: V,
        i: V,
        store: Option<V>,
        done: Block,
        int_res: bool,
        slow: Block,
    ) {
        use helpers::ta_code as tc;
        let (mk, es): (MemKind, i64) = match code {
            tc::I8 => (MemKind::I32S8, 1),
            tc::U8 | tc::U8C => (MemKind::I32U8, 1),
            tc::I16 => (MemKind::I32S16, 2),
            tc::U16 => (MemKind::I32U16, 2),
            tc::I32 => (MemKind::I32, 4),
            tc::U32 => (MemKind::I64U32, 4),
            tc::F32 => (MemKind::F32, 4),
            _ => (MemKind::F64, 8),
        };
        let at = if es == 1 {
            self.fb.binary(BinaryOp::Iadd, data, i)
        } else {
            let c = self.fb.iconst(PTR, es.trailing_zeros() as i64);
            let off = self.fb.binary(BinaryOp::Ishl, i, c);
            self.fb.binary(BinaryOp::Iadd, data, off)
        };
        match store {
            None if int_res => {
                if matches!(code, tc::F64 | tc::F32 | tc::U32) {
                    self.fb.jump(slow, &[]);
                } else {
                    let x = self.fb.load(mk, at, 0);
                    self.fb.jump(done, &[x]);
                }
            }
            None => {
                let x = self.fb.load(mk, at, 0);
                let f = match code {
                    tc::F64 => x,
                    tc::F32 => self.fb.convert(ConvOp::Promote, Type::F64, x),
                    _ => self.fb.convert(ConvOp::FromSint, Type::F64, x),
                };
                self.fb.jump(done, &[f]);
            }
            Some(n) => {
                match code {
                    tc::F64 => self.fb.store(MemKind::F64, at, n, 0),
                    tc::F32 => {
                        let x = self.fb.convert(ConvOp::Demote, Type::F32, n);
                        self.fb.store(MemKind::F32, at, x, 0);
                    }
                    tc::U8C => {
                        let x = match self.int32_of(n) {
                            // An int32: clamp as integers.
                            Some(x) => {
                                let (z, top) = (self.i32c(0), self.i32c(255));
                                let pos = self.fb.icmp(IntCC::Sgt, x, z);
                                let c = self.fb.select(pos, x, z);
                                let lt = self.fb.icmp(IntCC::Slt, c, top);
                                self.fb.select(lt, c, top)
                            }
                            None => {
                                // ToUint8Clamp: NaN and <= 0 give 0, >= 255 gives 255, else
                                // round half to even.
                                let zf = self.fb.f64const(0.0);
                                let top = self.fb.f64const(255.0);
                                let pos = self.fb.fcmp(FloatCC::Gt, n, zf);
                                let c = self.fb.select(pos, n, zf);
                                let lt = self.fb.fcmp(FloatCC::Lt, c, top);
                                let c = self.fb.select(lt, c, top);
                                let r = self.fb.unary(UnaryOp::Nearest, c);
                                self.fb.convert(ConvOp::ToSintSat, Type::I32, r)
                            }
                        };
                        self.fb.store(MemKind::I32U8, at, x, 0);
                    }
                    _ => {
                        // ToInt32, then keep the low bits (ToInt8 / ToUint16 / ... wrap).
                        let x = self.to_int32_fast(n);
                        let mk = match es {
                            1 => MemKind::I32U8,
                            2 => MemKind::I32U16,
                            _ => MemKind::I32,
                        };
                        self.fb.store(mk, at, x, 0);
                    }
                }
                self.fb.jump(done, &[]);
            }
        }
    }

    /// `obj.byteLength` with the result at `at`: the intrinsic ArrayBuffer / DataView getter's
    /// result ([`Helper::ByteLength`]), cached per site until JS runs or a collection (only JS
    /// can resize, transfer or detach a buffer or change a prototype chain); else the slow path.
    #[allow(clippy::too_many_arguments)]
    fn byte_len_read(
        &mut self,
        pc: usize,
        obj: V,
        drop: Option<usize>,
        at: usize,
        slow: Slow,
        t: DvVars,
        lv: Variable,
    ) -> Result<(), String> {
        let want = self.want_num(pc, at);
        let pre = self.stack.clone();
        let slow_b = self.fb.create_block();
        let join = self.fb.create_block();
        let param = want.then(|| self.fb.append_block_param(join, Type::F64));
        let tag = self.fb.load(MemKind::I32U8, obj, 0);
        let ot = self.i32c(TAG_OBJ as i64);
        let is_obj = self.fb.icmp(IntCC::Eq, tag, ot);
        let cont = self.fb.create_block();
        self.fb.brif(is_obj, cont, &[], slow_b, &[]);
        self.fb.seal_block(cont);
        self.fb.switch_to_block(cont);
        let gc = self.fb.load(PTR_MEM, obj, VALUE_PAYLOAD);
        let epa = self.ptrc(&crate::interpreter::GC_EPOCH as *const _ as i64);
        let ep = self.fb.load(MemKind::I32, epa, 0);
        let hit_b = self.fb.create_block();
        let hl = self.fb.append_block_param(hit_b, Type::F64);
        let refresh = self.fb.create_block();
        let (ok, co, ce, cl) = (
            self.fb.use_var(t.ok),
            self.fb.use_var(t.obj),
            self.fb.use_var(t.epoch),
            self.fb.use_var(lv),
        );
        let same = self.fb.icmp(IntCC::Eq, gc, co);
        let same_ep = self.fb.icmp(IntCC::Eq, ep, ce);
        let hit = self.fb.binary(BinaryOp::Band, ok, same);
        let hit = self.fb.binary(BinaryOp::Band, hit, same_ep);
        self.fb.brif(hit, hit_b, &[cl], refresh, &[]);
        self.fb.seal_block(refresh);
        self.fb.switch_to_block(refresh);
        self.fb.mark_cold();
        let n = self
            .call(Helper::ByteLength, &[self.frame, obj])
            .expect("ByteLength returns a length");
        let zf = self.fb.f64const(0.0);
        let got = self.fb.fcmp(FloatCC::Ge, n, zf);
        self.fb.def_var(t.ok, got);
        self.fb.def_var(t.obj, gc);
        self.fb.def_var(t.epoch, ep);
        self.fb.def_var(lv, n);
        self.fb.brif(got, hit_b, &[n], slow_b, &[]);
        self.fb.seal_block(hit_b);
        self.fb.switch_to_block(hit_b);
        if let Some(i) = drop {
            self.drop_at(i);
        }
        match param {
            Some(_) => self.fb.jump(join, &[hl]),
            None => {
                self.store_entry(at, Entry::Num(hl));
                self.fb.jump(join, &[]);
            }
        }
        self.fb.seal_block(slow_b);
        self.fb.switch_to_block(slow_b);
        self.stack = pre.clone();
        if self.slow_path(pc, slow) {
            self.slow_to_join(pc, at, want, join);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = pre[..at].to_vec();
        self.stack.push(match param {
            Some(p) => Entry::Num(p),
            None => Entry::Boxed,
        });
        Ok(())
    }

    /// `obj.<names[n]>` through the site's IC (or `length`) with the result at `at`.
    #[allow(clippy::too_many_arguments)]
    fn prop_read(
        &mut self,
        pc: usize,
        obj: V,
        n: u32,
        c: u32,
        drop: Option<usize>,
        at: usize,
        slow: Slow,
        src: Option<Src>,
    ) -> Result<(), String> {
        if let Some(g) = self.plan.dget.get(&pc).cloned() {
            if self.inline_getter(pc, obj, drop, at, slow, &g) {
                return Ok(());
            }
        }
        // A getter called directly (see `call::AccSite`): not on a receiver borrowed from an
        // environment, which could move while it runs.
        if let (Some(a), false) = (
            self.plan.dacc.get(&pc).cloned(),
            src.is_some_and(|s| s.in_env()),
        ) {
            let pre = self.stack.clone();
            let d = pre.len();
            let miss = self.fb.create_block();
            let join = self.fb.create_block();
            layout::accessor_probe(
                &mut self.fb,
                obj,
                &a.shapes,
                a.slot,
                a.word as u64,
                false,
                miss,
            );
            self.accessor_call(pc, obj, None);
            if let Some(i) = drop {
                self.drop_at(i);
            }
            if at != d {
                let (so, dof) = (self.soff(d), self.soff(at));
                let sp = self.stackp;
                self.copy_value(sp, so, sp, dof);
            }
            self.fb.jump(join, &[]);
            self.fb.seal_block(miss);
            self.fb.switch_to_block(miss);
            self.stack = pre.clone();
            if self.slow_path(pc, slow) {
                self.slow_to_join(pc, at, false, join);
            }
            self.fb.seal_block(join);
            self.fb.switch_to_block(join);
            self.stack = pre[..at].to_vec();
            self.stack.push(Entry::Boxed);
            return Ok(());
        }
        if let Some((t, lv)) = self.bl_vars.get(&pc).copied() {
            return self.byte_len_read(pc, obj, drop, at, slow, t, lv);
        }
        let is_len = &*self.chunk.names[n as usize] == "length";
        let ic = if is_len {
            None
        } else {
            layout::prop_ic(self.chunk, c)
        };
        if !is_len && ic.is_none() {
            return self.slow_only(pc, slow);
        }
        let want = is_len || self.want_num(pc, at);
        let pre = self.stack.clone();
        let miss = self.fb.create_block();
        let join = self.fb.create_block();
        let param = want.then(|| self.fb.append_block_param(join, Type::F64));
        // A local that held a typed array at compile time: its cached length first (the
        // Array path would miss on it every time), then the usual order.
        let ta_first = is_len
            && matches!(src, Some(Src::Slot(s)) if self.ta_kinds.get(s as usize).is_some_and(|&k| k != 0))
            && self.ta_len_vars.contains_key(&pc);
        if ta_first {
            let t = self.ta_len_vars[&pc];
            let arr = self.fb.create_block();
            let gc = layout::side_table_object(&mut self.fb, obj, arr);
            self.seal_current();
            let (co, cl) = (self.fb.use_var(t.obj), self.fb.use_var(t.len));
            let same = self.fb.icmp(IntCC::Eq, gc, co);
            let hit = self.fb.create_block();
            self.fb.brif(same, hit, &[], arr, &[]);
            self.fb.seal_block(hit);
            self.fb.switch_to_block(hit);
            if let Some(i) = drop {
                self.drop_at(i);
            }
            self.fb.jump(join, &[cl]);
            self.fb.seal_block(arr);
            self.fb.switch_to_block(arr);
        }
        match &ic {
            None => {
                let tracked = src.and_then(|k| self.arr_vars.get(&k).copied());
                if let (Some(a), None) = (tracked, drop) {
                    // The view (and the length next to it) is still valid when nothing that
                    // could have changed the array's length or storage ran since it was taken:
                    // no JS, no write of its binding, no property store (element stores keep
                    // it: the inline path never appends). Loop-invariant in a JS-free loop.
                    let kind = self.fb.use_var(a.kind);
                    let len = self.fb.use_var(a.len);
                    let zero = self.i32c(0);
                    let valid = self.fb.icmp(IntCC::Ne, kind, zero);
                    let fresh = self.fb.create_block();
                    self.fb.brif(valid, join, &[len], fresh, &[]);
                    self.fb.seal_block(fresh);
                    self.fb.switch_to_block(fresh);
                    self.fb.mark_cold();
                }
                let x = layout::length(&mut self.fb, obj, miss);
                self.seal_current();
                // A tracked array: refresh its element-storage view next to its length.
                if let Some(a) = tracked {
                    let (kind, base, count) = layout::array_view(&mut self.fb, obj);
                    self.fb.def_var(a.kind, kind);
                    self.fb.def_var(a.base, base);
                    self.fb.def_var(a.count, count);
                    self.fb.def_var(a.len, x);
                }
                if let Some(i) = drop {
                    self.drop_at(i);
                }
                self.fb.jump(join, &[x]);
            }
            Some(ic) if want => {
                // A data property holding a non-Number: the slow path re-reads it (no getter
                // can run: the IC only bakes data properties).
                let f = layout::prop_get_num(&mut self.fb, obj, ic, miss);
                self.seal_current();
                if let Some(i) = drop {
                    self.drop_at(i);
                }
                self.fb.jump(join, &[f]);
            }
            Some(ic) => {
                // A refcounted value of a data property (not wanted as a Number): cloned out
                // by `Helper::UnpackClone` into the result entry (which may be the receiver's).
                let refc = (!want && drop.is_none_or(|i| i == at)).then(|| {
                    let b = self.fb.create_block();
                    let w = self.fb.append_block_param(b, Type::I64);
                    (b, w)
                });
                let (tag, payload) =
                    layout::prop_get(&mut self.fb, obj, ic, miss, refc.map(|r| r.0));
                // Both paths releasing the receiver: one shared copy of the release and the
                // result stores, entered with the result's tag and payload.
                let fin = (refc.is_some() && drop.is_some()).then(|| {
                    let b = self.fb.create_block();
                    let t = self.fb.append_block_param(b, Type::I32);
                    let p = self.fb.append_block_param(b, Type::I64);
                    (b, t, p)
                });
                if let Some((b, w)) = refc {
                    let cont = self.fb.create_block();
                    self.fb.jump(cont, &[]);
                    self.fb.seal_block(b);
                    self.fb.switch_to_block(b);
                    let dst = self.sptr(at);
                    // An object (or string) takes its reference inline, before the receiver
                    // in the same entry is released; a BigInt or Symbol goes to the helper.
                    let (is_obj, is_str, payload) = layout::word_counted(&mut self.fb, w);
                    let rc_so = layout::rc_strong_offset();
                    let counted = match rc_so {
                        Some(_) => self.fb.binary(BinaryOp::Bor, is_obj, is_str),
                        None => is_obj,
                    };
                    let inc_b = self.fb.create_block();
                    let call_b = self.fb.create_block();
                    self.fb.brif(counted, inc_b, &[], call_b, &[]);
                    self.fb.seal_block(inc_b);
                    self.fb.seal_block(call_b);
                    self.fb.switch_to_block(inc_b);
                    let so = rc_so.unwrap_or(crate::value::GC_STRONG_OFFSET as i32);
                    self.retain_inline(payload, so);
                    let objt = self.i32c(TAG_OBJ as i64);
                    let strt = self.i32c(TAG_STR as i64);
                    let tag = self.fb.select(is_obj, objt, strt);
                    if let Some((f, ..)) = fin {
                        self.fb.jump(f, &[tag, payload]);
                    } else {
                        self.fb.store(MemKind::I32U8, dst, tag, 0);
                        self.fb.store(MemKind::I64, dst, payload, VALUE_PAYLOAD);
                        self.fb.jump(join, &[]);
                    }
                    self.fb.switch_to_block(call_b);
                    let cv = self.i32c(drop.is_some() as i64);
                    self.call(Helper::UnpackClone, &[dst, w, cv]);
                    self.fb.jump(join, &[]);
                    self.fb.seal_block(cont);
                    self.fb.switch_to_block(cont);
                }
                self.seal_current();
                if want {
                    // A data property holding a non-Number: the slow path re-reads it (no
                    // getter can run: the IC only bakes data properties).
                    let four = self.i32c(TAG_NUM as i64);
                    let is = self.fb.icmp(IntCC::Eq, tag, four);
                    let ok = self.fb.create_block();
                    self.fb.brif(is, ok, &[], miss, &[]);
                    self.fb.seal_block(ok);
                    self.fb.switch_to_block(ok);
                    if let Some(i) = drop {
                        self.drop_at(i);
                    }
                    let f = self.fb.convert(ConvOp::Bitcast, Type::F64, payload);
                    self.fb.jump(join, &[f]);
                } else {
                    let (tag, payload) = match fin {
                        Some((f, t, p)) => {
                            self.fb.jump(f, &[tag, payload]);
                            self.fb.seal_block(f);
                            self.fb.switch_to_block(f);
                            (t, p)
                        }
                        None => (tag, payload),
                    };
                    if let Some(i) = drop {
                        self.drop_at(i);
                    }
                    let o = self.soff(at);
                    self.fb.store(MemKind::I32U8, self.stackp, tag, o);
                    let byte = self.fb.convert(ConvOp::Wrap, Type::I32, payload);
                    self.fb
                        .store(MemKind::I32U8, self.stackp, byte, o + VALUE_BOOL);
                    self.fb
                        .store(MemKind::I64, self.stackp, payload, o + VALUE_PAYLOAD);
                    self.fb.jump(join, &[]);
                }
            }
        }
        self.fb.seal_block(miss);
        self.fb.switch_to_block(miss);
        if is_len {
            // No view on the slow path.
            if let Some(a) = src.and_then(|k| self.arr_vars.get(&k).copied()) {
                self.reset_vars(&[(a.kind, Type::I32)]);
            }
            // A typed array's `length` ([`Helper::TaLength`]), cached per site until JS runs
            // (only JS can resize or detach its buffer or give it an own `length`); the cached
            // handle is trusted only with `ic_plain` clear, as in `ta_access`.
            {
                let cache = self.ta_len_vars.get(&pc).copied();
                let slow_b = self.fb.create_block();
                let gc = layout::side_table_object(&mut self.fb, obj, slow_b);
                self.seal_current();
                let hit = self.fb.create_block();
                let hl = self.fb.append_block_param(hit, Type::F64);
                if let Some(t) = cache.filter(|_| !ta_first) {
                    let refresh = self.fb.create_block();
                    let (co, cl) = (self.fb.use_var(t.obj), self.fb.use_var(t.len));
                    let same = self.fb.icmp(IntCC::Eq, gc, co);
                    self.fb.brif(same, hit, &[cl], refresh, &[]);
                    self.fb.seal_block(refresh);
                    self.fb.switch_to_block(refresh);
                    self.fb.mark_cold();
                }
                let n = self
                    .call(Helper::TaLength, &[self.frame, obj])
                    .expect("TaLength returns a length");
                let zf = self.fb.f64const(0.0);
                let got = self.fb.fcmp(FloatCC::Ge, n, zf);
                if let Some(t) = cache {
                    let zp = self.ptrc(0);
                    let co = self.fb.select(got, gc, zp);
                    self.fb.def_var(t.obj, co);
                    self.fb.def_var(t.len, n);
                }
                self.fb.brif(got, hit, &[n], slow_b, &[]);
                self.fb.seal_block(hit);
                self.fb.switch_to_block(hit);
                if let Some(i) = drop {
                    self.drop_at(i);
                }
                self.fb.jump(join, &[hl]);
                self.fb.seal_block(slow_b);
                self.fb.switch_to_block(slow_b);
            }
        }
        self.stack = pre.clone();
        if self.slow_path(pc, slow) {
            self.slow_to_join(pc, at, want, join);
        }
        self.fb.seal_block(join);
        self.fb.switch_to_block(join);
        self.stack = pre[..at].to_vec();
        self.stack.push(match param {
            Some(p) => Entry::Num(p),
            None => Entry::Boxed,
        });
        Ok(())
    }
}
