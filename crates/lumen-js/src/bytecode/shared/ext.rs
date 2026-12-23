//! The JS extension ops of the shared loop (see `translate::ext`).

use lumen_vm::bytecode::{ExtCtx, ExtFlow};

use super::lang::{JsLang, JsThread};
use super::translate::{ext, BIT_KINDS};
use crate::bytecode::ctor_plan;
use crate::interpreter::frames::SITE_PC;
use crate::value::Value;

pub(super) fn run(l: &mut JsLang, th: &mut JsThread, cx: ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let (a, b, c) = (cx.insn.a(), cx.insn.b(), cx.insn.c());
    let base = cx.base;
    match cx.insn.opcode() {
        ext::NEW_PREP => new_prep(l, th, &cx),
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
        op if (ext::IR..ext::IR_END).contains(&op) => crate::ir::runtime::run(l, th, &cx),
        op => {
            let e = l.0.throw("InternalError", format!("shared loop: bad extension op {op}"));
            Err(l.abrupt(e))
        }
    }
}

/// `ext::NEW_PREP`: set up a direct construct, or construct here and skip the call.
fn new_prep(l: &mut JsLang, th: &mut JsThread, cx: &ExtCtx<'_, JsLang>) -> Result<ExtFlow<Value>, Value> {
    let (a, argc) = (cx.base + cx.insn.a(), cx.insn.b());
    l.0.cur_site = SITE_PC | cx.insn.aux;
    let callee = th.slot(a).clone();
    let r = ctor_plan::construct_with_plan(&mut l.0, &callee, &callee, &th.slots_mut(a + 1, argc)[..]);
    #[cfg(feature = "jit")]
    if let Value::Obj(c) = &callee {
        // Weak: the code of a method must not keep its class.
        let by = || Some(std::rc::Rc::new(crate::value::Gc::downgrade(c)) as std::rc::Rc<dyn std::any::Any>);
        cx.proto.jit.note_maker(cx.pc + cx.insn.len as usize - 1, crate::value::Gc::as_ptr(c) as usize, by);
    }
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

/// Whether `new callee(args)` is this realm's `new Array(..)` making the array of its arguments:
/// not the one-Number form, which sets a length and may throw. Its prototype is always
/// `%Array.prototype%` (`Array.prototype` is not writable).
#[cfg(feature = "jit")]
fn array_literal_new(i: &crate::interpreter::Interp, callee: &Value, args: &[Value]) -> bool {
    let Value::Obj(o) = callee else { return false };
    if matches!(args, [Value::Num(_)]) {
        return false;
    }
    let native = o.try_borrow().is_ok_and(|b| matches!(b.call, crate::value::Callable::Native(_)));
    native && crate::bytecode::inline_callback::is_array_ctor(i, o)
}

/// `ExtJit::LeafBranch` of `ext::NEW_PREP`: [`new_prep`] when no collector poll is due and
/// the construct neither runs code nor throws (a planned constructor, or a direct one whose
/// `prototype` is a data property); anything else declines.
#[cfg(feature = "jit")]
pub(super) unsafe extern "C" fn new_leaf(lang: *mut u8, proto: *const u8, pc: u32, regs: *mut u8) -> u32 {
    let i = &mut (*(lang as *mut JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let w = p.code[pc as usize];
    let (a, argc) = (lumen_vm::bytecode::insn::a_of(w), lumen_vm::bytecode::insn::b_of(w) as usize);
    let tick = i.gc_tick.wrapping_add(1);
    if tick & crate::interpreter::GC_CALL_POLL_MASK == 0
        || i.terminating
        || lumen_common::buffer::gc_pressure()
        || (crate::cpuprof::pending() && i.cpu_prof.is_some())
    {
        return 1;
    }
    let regs = (regs as *mut Value).add(a);
    let callee = &*regs;
    if let (0, Value::Obj(f)) = (argc, callee) {
        if let Some(v) = crate::builtins::collections::construct_empty(i, f) {
            i.gc_tick = tick;
            *regs = v;
            return 2;
        }
    }
    if let (1, Value::Obj(f)) = (argc, callee) {
        if let Some(v) = crate::builtins::collections::construct_of(i, f, &*regs.add(1)) {
            i.gc_tick = tick;
            *regs.add(1) = Value::Undefined;
            *regs = v;
            return 2;
        }
    }
    if let Some((plan, proto)) = ctor_plan::planned(i, callee, callee) {
        i.gc_tick = tick;
        i.cur_site = SITE_PC | p.code[pc as usize + 1];
        let v = plan.instantiate_taking(proto, std::slice::from_raw_parts_mut(regs.add(1), argc));
        for k in 1..=argc {
            *regs.add(k) = Value::Undefined;
        }
        *regs = Value::Obj(v);
        return 2;
    }
    if array_literal_new(i, callee, std::slice::from_raw_parts(regs.add(1), argc)) {
        i.gc_tick = tick;
        let vals = std::slice::from_raw_parts_mut(regs.add(1), argc);
        let v = i.make_array_iter(vals.iter_mut().map(std::mem::take));
        *regs = v;
        return 2;
    }
    if let Some(v) = crate::builtins::typedarray::construct_view(i, callee, std::slice::from_raw_parts(regs.add(1), argc)) {
        i.gc_tick = tick;
        for k in 1..=argc {
            *regs.add(k) = Value::Undefined;
        }
        *regs = v;
        return 2;
    }
    let Some(inst) = super::direct_instance_plain(i, callee) else { return 1 };
    i.cur_site = SITE_PC | p.code[pc as usize + 1];
    std::ptr::drop_in_place(regs.add(argc + 1));
    for k in (0..=argc).rev() {
        std::ptr::write(regs.add(k + 1), std::ptr::read(regs.add(k)));
    }
    std::ptr::write(regs, Value::Obj(inst));
    i.vm_shared.construct_next = true;
    0
}

