//! The JS extension ops of the shared loop (see `translate::ext`).

use lumen_vm::bytecode::{ExtCtx, ExtFlow};

use super::lang::{JsLang, JsThread};
use super::translate::{ext, BIT_KINDS};
use crate::bytecode::{ctor_plan, run_vm, Op, VmStep};
use crate::interpreter::frames::SITE_PC;
use crate::value::Value;

pub(super) fn run(l: &mut JsLang, th: &mut JsThread, cx: ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let data = &cx.proto.data;
    let chunk = data.chunk();
    let (a, b, c) = (cx.insn.a(), cx.insn.b(), cx.insn.c());
    let base = cx.base;
    match cx.insn.opcode() {
        ext::NEW_PREP => new_prep(l, th, &cx),
        ext::LOAD_LOCAL => {
            let v = th.slot(base + b).clone();
            if matches!(v, Value::Empty) {
                let msg = format!("cannot access '{}' before initialization", chunk.slot_names[b]);
                let e = l.0.throw("ReferenceError", msg);
                return Err(l.abrupt(e));
            }
            th.set_slot(base + a, v);
            Ok(ExtFlow::Next)
        }
        ext::LOOSE_EQ | ext::LOOSE_NE => {
            let (x, y) = (th.slot(base + b), th.slot(base + c));
            let eq = match (x, y) {
                (Value::Num(p), Value::Num(q)) => p == q,
                _ => {
                    let (x, y) = (x.clone(), y.clone());
                    match l.0.loose_equals(&x, &y) {
                        Ok(t) => t,
                        Err(e) => return Err(l.abrupt(e)),
                    }
                }
            };
            th.set_slot(base + a, Value::Bool(eq != (cx.insn.opcode() == ext::LOOSE_NE)));
            Ok(ExtFlow::Next)
        }
        op if (ext::BIT..ext::BIT_END).contains(&op) => {
            let kind = BIT_KINDS[(op - ext::BIT) as usize];
            let v = match (th.slot(base + b), th.slot(base + c)) {
                (Value::Num(p), Value::Num(q)) => Value::Num(kind.num(*p, *q)),
                (x, y) => {
                    let (x, y) = (x.clone(), y.clone());
                    match l.0.binary(kind.name(), x, y) {
                        Ok(v) => v,
                        Err(e) => return Err(l.abrupt(e)),
                    }
                }
            };
            th.set_slot(base + a, v);
            Ok(ExtFlow::Next)
        }
        ext::LOAD_NAME | ext::LOAD_NAME_CALL | ext::STORE_NAME => names(l, th, &cx),
        ext::DEBUGGER => {
            lumen_vm::bytecode::debug::stop(l, th, cx.pc);
            Ok(ExtFlow::Next)
        }
        _ => generic(l, th, &cx),
    }
}

/// `ext::NEW_PREP`: set up a direct construct, or construct here and skip the call.
fn new_prep(l: &mut JsLang, th: &mut JsThread, cx: &ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let (a, argc) = (cx.base + cx.insn.a(), cx.insn.b());
    l.0.cur_site = SITE_PC | cx.insn.aux;
    let callee = th.slot(a).clone();
    let r = ctor_plan::construct_with_plan(&mut l.0, &callee, &callee, &th.slots_mut(a + 1, argc)[..]);
    let r = match r {
        Some(r) => r,
        None => match super::direct_instance(&mut l.0, &callee) {
            Ok(Some(inst)) => {
                let regs = th.slots_mut(a, argc + 2);
                for k in (0..=argc).rev() {
                    regs[k + 1] = std::mem::take(&mut regs[k]);
                }
                regs[0] = Value::Obj(inst);
                l.0.vm_shared.construct_next = true;
                return Ok(ExtFlow::Next);
            }
            Ok(None) => l.0.construct(callee, &th.slots_mut(a + 1, argc)[..]),
            Err(e) => Err(e),
        },
    };
    match r {
        Ok(v) => {
            let regs = th.slots_mut(a, argc + 1);
            for r in &mut regs[1..] {
                *r = Value::Undefined;
            }
            regs[0] = v;
            Ok(ExtFlow::Jump(cx.insn.aux2 as usize))
        }
        Err(e) => Err(l.abrupt(e)),
    }
}

/// Binding reads and writes by name or capture (`ext::LOAD_NAME`, `LOAD_NAME_CALL`,
/// `STORE_NAME`), through the chunk's name and capture caches.
fn names(l: &mut JsLang, th: &mut JsThread, cx: &ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let chunk = cx.proto.data.chunk();
    let jpc = cx.insn.aux as usize;
    let at = cx.base + cx.insn.a();
    let f = l.0.vm_shared.frames.last().expect("a JS frame runs");
    // SAFETY: the frame's environment outlives the op; the frame stack is only pushed and
    // popped around nested runs, which restore it.
    let env = unsafe { &*(&*f.env as *const crate::interpreter::Env) };
    let i = &mut l.0;
    let r = match chunk.ops[jpc] {
        Op::LoadName(n, c) => chunk.load_name_ic(i, env, n, c).map(|v| th.set_slot(at, v)),
        Op::LoadCap(n) => chunk.load_cap_ic(i, env, n).map(|v| th.set_slot(at, v)),
        Op::LoadNameForCall(n, c) => match chunk.name_ic_hit(i, env, c).or_else(|| chunk.name_ic_fill(i, env, n, c)) {
            Some(v) => {
                th.set_slot(at, Value::Undefined);
                th.set_slot(at + 1, v);
                Ok(())
            }
            None => i.get_var_with(&chunk.names[n as usize], env).map(|(callee, with_this)| {
                th.set_slot(at, with_this.unwrap_or(Value::Undefined));
                th.set_slot(at + 1, callee);
            }),
        },
        Op::StoreNameCached(n, c) => {
            let v = std::mem::take(&mut th.slots_mut(at, 1)[0]);
            chunk.store_name_ic(i, env, n, c, v)
        }
        Op::StoreCap(n) | Op::StoreCapInit(n) => {
            let init = matches!(chunk.ops[jpc], Op::StoreCapInit(_));
            let v = std::mem::take(&mut th.slots_mut(at, 1)[0]);
            chunk.store_cap_ic(i, env, n, v, init)
        }
        op => unreachable!("not a binding op: {op:?}"),
    };
    match r {
        Ok(()) => Ok(ExtFlow::Next),
        Err(e) => Err(l.abrupt(e)),
    }
}

/// Run the JS op at the instruction's aux pc on the JS interpreter (one step), its operands
/// the stack registers `R(A..A+B)`.
#[inline(never)]
fn generic(l: &mut JsLang, th: &mut JsThread, cx: &ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let data = &cx.proto.data;
    let chunk = data.chunk();
    let jpc = cx.insn.aux as usize;
    let (a, pops) = (cx.insn.a(), cx.insn.b());
    let ns = chunk.n_slots;
    let s0 = data.s0 as usize;
    let env = l.0.vm_shared.frames.last().expect("a JS frame runs").env.clone();
    let mut stack = std::mem::take(&mut l.0.vm_shared.scratch);
    stack.clear();
    let regs = th.slots_mut(cx.base, cx.proto.max_stack as usize);
    let (slots, rest) = regs.split_at_mut(ns);
    let (this, sregs) = rest.split_at_mut(1);
    let at = a - s0;
    for r in &mut sregs[at..at + pops] {
        stack.push(std::mem::take(r));
    }
    let mut next = jpc;
    let mut handlers = Vec::new();
    let r = run_vm::<true>(&mut l.0, chunk, &env, slots, &mut stack, &mut next, &this[0], &mut handlers);
    let flow = match r {
        Ok(VmStep::Done(Value::Empty)) => {
            for (k, v) in stack.drain(..).enumerate() {
                sregs[at + k] = v;
            }
            let len = if matches!(chunk.ops[jpc], Op::InEnv(_)) { 2 } else { 1 };
            if next == jpc + len {
                Ok(ExtFlow::Next)
            } else {
                Ok(ExtFlow::Jump(data.pc_map[next] as usize))
            }
        }
        Ok(VmStep::Done(v)) => {
            stack.clear();
            sregs[0] = v;
            Ok(ExtFlow::Jump(data.epilogue as usize))
        }
        Ok(VmStep::Await(_)) => {
            stack.clear();
            let e = l.0.throw("InternalError", "await in a synchronous body");
            Err(l.abrupt(e))
        }
        Err(e) => {
            stack.clear();
            Err(l.abrupt(e))
        }
    };
    l.0.vm_shared.scratch = stack;
    flow
}

/// `ExtJit::Leaf` of `ext::LOAD_NAME` / `LOAD_NAME_CALL`: a binding read that hits the chunk's
/// name or capture cache, written to its registers; anything else declines.
pub(super) unsafe extern "C" fn name_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let l = &*(lang as *const JsLang);
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let (w, jpc) = (p.code[pc as usize], p.code[pc as usize + 1] as usize);
    let a = lumen_vm::bytecode::insn::a_of(w);
    let chunk = p.data.chunk();
    let Some(f) = l.0.vm_shared.frames.last() else { return 1 };
    let env: &crate::interpreter::Env = &f.env;
    let regs = regs as *mut Value;
    match chunk.ops[jpc] {
        Op::LoadName(_, c) => match chunk.name_ic_hit(&l.0, env, c) {
            Some(v) => *regs.add(a) = v,
            None => return 1,
        },
        Op::LoadCap(n) => match chunk.cap_ic_hit(env, n) {
            Some(v) => *regs.add(a) = v,
            None => return 1,
        },
        Op::LoadNameForCall(_, c) => match chunk.name_ic_hit(&l.0, env, c) {
            Some(v) => {
                *regs.add(a) = Value::Undefined;
                *regs.add(a + 1) = v;
            }
            None => return 1,
        },
        _ => return 1,
    }
    0
}
