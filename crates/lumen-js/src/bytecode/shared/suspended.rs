//! Adapter for private, synchronous generators in the shared loop inliner.

use super::{JsLang, FN_PRIMED, FN_SUSPENDS};
use crate::interpreter::Interp;
use crate::value::{Callable, Gc, Value};
use lumen_vm::bytecode::jit::{FieldName, RecordKind, Suspension};
use lumen_vm::bytecode::Proto;
use std::sync::Arc;

pub(super) fn note(th: &super::JsThread, callee: &Value) {
    let Some(o) = callee.as_obj().and_then(|o| o.try_borrow().ok()) else { return };
    let Callable::User(u) = &o.call else { return };
    if let Some(body) = u.body.as_ref().filter(|_| u.func.is_generator && !u.func.is_async) {
        th.note_suspended(&body.proto);
    }
}

pub(super) fn plan(i: &Interp, p: &Proto<JsLang>) -> Option<(Suspension, Value)> {
    let ir = p.data.ir.as_ref()?;
    let chunk = &ir.chunk;
    if p.data.fn_flags.get() & (FN_SUSPENDS | FN_PRIMED) != FN_SUSPENDS || !ir.func.is_generator
        || ir.func.is_async || ir.later.is_some() || chunk.arguments_slot.is_some() || chunk.rest_slot.is_some()
    {
        return None;
    }
    let g = i.extra_protos.get("%GeneratorPrototype%")?.try_borrow().ok()?;
    let next = g.props.data_at(g.props.slot_of("next")?)?;
    if !crate::builtins::resumes_generator(&next) { return None; }
    let spec = Suspension { params: chunk.n_params, receiver: Some(chunk.n_slots), start, of: Arc::new(Parked) };
    Some((spec, next))
}

/// Check the ordinary prototype chain without reading an accessor. The
/// function keeps the binding, and the compiled unit pins the saved method.
fn binding(i: &Interp, callee: &Value, expected: *const u8, next: u64) -> Option<u64> {
    if i.terminating || i.multi_realm() || i.vm_shared.construct_next || i.vm_shared.debug.attached() || i.cpu_prof.is_some()
        || i.depth + 1 >= i.depth_limit || i.depth >= i.max_depth
    {
        return None;
    }
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() { return None; }
    let f = callee.as_obj()?.try_borrow().ok()?;
    let Callable::User(u) = &f.call else { return None };
    if std::rc::Rc::as_ptr(&u.body.as_ref()?.proto).cast::<u8>() != expected || !u.func.is_generator || u.func.is_async {
        return None;
    }
    let proto = f.props.data_packed(f.props.slot_of("prototype")?)?;
    let Value::Obj(instance) = proto.unpack() else { return None };
    // find_symbol checks every holder, declining exotics and accessors.
    let method = i.find_symbol(&instance, i.iterator_sym.as_ref()?, |p| p.value())??;
    let g = i.extra_protos.get("%GeneratorPrototype%")?;
    let o = instance.try_borrow().ok()?;
    if !o.proto.as_ref().is_some_and(|p| Gc::ptr_eq(p, g)) || o.props.get("next").is_some() {
        return None;
    }
    let parent = g.try_borrow().ok()?;
    if parent.props.data_word(parent.props.slot_of("next")?)? != next { return None; }
    crate::builtins::returns_receiver(&method).then(|| proto.bits())
}

unsafe extern "C" fn start(lang: *mut u8, word: u64, expected: *const u8, next: u64) -> u64 {
    // SAFETY: native code supplies its interpreter and a live borrowed callee word.
    let i = &(*lang.cast::<JsLang>()).0;
    let callee = crate::builtins::collections::borrowed(word);
    let Some(proto) = binding(i, &callee, expected, next) else { return 0 };
    #[cfg(test)]
    STARTED.set(STARTED.get() + 1);
    proto
}

#[cfg(test)]
std::thread_local! {
    static STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static REBUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Parked;

impl RecordKind for Parked {
    fn tag(&self) -> u8 { super::emit::TAG_OBJ }
    fn resume_only(&self) -> bool { true }
    fn field(&self, _: FieldName) -> Option<usize> { None }
    fn alike(&self, other: &dyn RecordKind) -> bool { (other as &dyn std::any::Any).is::<Self>() }
    fn writes(&self) -> &'static [lumen_codegen::ir::AliasClass] { &[] }

    unsafe fn make(&self, lang: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        #[cfg(test)]
        REBUILT.set(REBUILT.get() + 1);
        // SAFETY: a suspension's fields are the checked binding and its frame image.
        let slots = std::slice::from_raw_parts(values.cast::<Value>(), n);
        let [callee, prototype, Value::Num(pc), regs @ ..] = slots else { unreachable!("a parked frame") };
        *to.cast::<Value>() = (*lang.cast::<JsLang>()).0.parked_generator(callee, prototype, *pc as usize, regs);
    }

    unsafe fn busy(&self, _: *mut u8) -> bool { true }
    unsafe fn words(&self, _: *mut u8, _: &[u64], _: u32) -> u64 { unreachable!("made only at a point") }
}

/// The global `name` once a script has run.
#[cfg(test)]
fn global_after(engine: &mut crate::Engine, source: &str, name: &str) -> Value {
    assert!(matches!(engine.eval(source, false), Ok(crate::Completion::Value(_))));
    let value = engine.interp.global.borrow().props.get(name).unwrap().value();
    value
}

/// Warm up in bytecode, then request the whole method synchronously. An
/// interpreter comparison by itself would miss a loop that always fell back.
#[cfg(all(test, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[test]
fn a_private_loop_finishes_without_parking_a_frame() {
    let mut engine = crate::Engine::new();
    engine.set_tier(crate::bytecode::Tier::Bytecode);
    engine.set_tier_threshold(0);
    engine.set_jit_mode(crate::JitMode::Disabled);
    let source = r#"
        function* remainders(n) { for (let k = 0; k < n; ++k) yield k % 5; }
        function total(n) {
            let s = 0;
            for (const x of remainders(n)) s += x;
            return s;
        }
        for (let i = 0; i < 12; ++i) total(i);
    "#;
    let f = global_after(&mut engine, source, "total");
    let body = super::body_of(f.as_obj().unwrap()).unwrap();
    let p = &body.proto;
    engine.set_jit_mode(crate::JitMode::Eager);
    p.request_native();
    STARTED.set(0);
    REBUILT.set(0);
    let result = engine.eval("total(14)", false).unwrap();
    assert!(matches!(result, crate::Completion::Value(text) if text == "26"));
    if p.jit.has_code() {
        assert_eq!(STARTED.get(), 1);
        assert_eq!(REBUILT.get(), 0);
    }
}

#[test]
fn private_start_checks_the_actual_call_and_saved_method() {
    let mut engine = crate::Engine::new();
    engine.set_tier(crate::bytecode::Tier::Bytecode);
    engine.set_tier_threshold(0);
    engine.set_jit_mode(crate::JitMode::Disabled);
    let f = global_after(&mut engine, "function* values() { yield 1; } values().next();", "values");
    let body = super::body_of(f.as_obj().unwrap()).unwrap();
    let expected = std::rc::Rc::as_ptr(&body.proto).cast::<u8>();
    let (_, next) = plan(&engine.interp, &body.proto).unwrap();
    let word = crate::value::PackedValue::bits_of(&next);
    let i = &mut engine.interp;
    assert!(!i.stack_guard());
    assert!(binding(i, &f, expected, word).is_some());
    assert!(binding(i, &f, std::ptr::null(), word).is_none());
    assert!(binding(i, &f, expected, 0).is_none());
    i.vm_shared.construct_next = true;
    assert!(binding(i, &f, expected, word).is_none());
    assert!(i.vm_shared.construct_next);
    i.vm_shared.construct_next = false;
}

#[test]
fn restored_yield_receives_the_next_argument_without_running_the_prefix() {
    use crate::builtins::{generator_sent, Given};
    use crate::bytecode::Tier;
    use lumen_vm::bytecode::Op;

    let mut engine = crate::Engine::new();
    engine.set_tier(Tier::Bytecode);
    engine.set_tier_threshold(0);
    engine.set_jit_mode(crate::JitMode::Disabled);
    let source = "function* f() { const sent = yield 3; yield sent; return 34; } f().next();";
    let f = global_after(&mut engine, source, "f");
    let body = super::body_of(f.as_obj().unwrap()).unwrap();
    let p = &body.proto;
    let (_, next) = plan(&engine.interp, p).unwrap();
    let prototype = f.as_obj().unwrap().borrow().props.get("prototype").unwrap().value();
    let (pc, _) = p.insns().find(|(_, i)| i.op() == Some(Op::Yield)).unwrap();
    let regs = vec![Value::Undefined; p.max_stack as usize];
    let restored = engine.interp.parked_generator(&f, &prototype, pc + 1, &regs);
    let sent = generator_sent(&mut engine.interp, &restored, &next, Value::Num(19.0));
    assert!(matches!(sent, Some(Ok(Given::Value(Value::Num(n)))) if n == 19.0));
    let end = generator_sent(&mut engine.interp, &restored, &next, Value::Undefined);
    assert!(matches!(end, Some(Ok(Given::End(Value::Num(n)))) if n == 34.0));
}
