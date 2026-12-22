//! `WebAssembly.Tag`, `WebAssembly.Exception` and `WebAssembly.JSTag`: their argument checks, and how
//! exceptions pass between JS and wasm. An exception keeps one JS object while it travels: the
//! engine's [`Exn`] holds the object once JS has seen it, and a thrown object re-enters wasm with its
//! own tag and payload. Any other JS value enters as an exception of the `JSTag` tag.

use std::rc::Rc;

use lumen_js::embed::{CloneBrand, NativeIdentityOwner, OpResult, TaKind};
use lumen_bind::CtorRet;

use super::*;
use crate::wasm::exn::{Abort, Exn};

/// Marks the `RuntimeError` of a trap: wasm must not catch it when it comes back through JS.
const TRAP_SLOT: &str = "#\u{0}wasm_trap";
const STACK_OVERFLOW: &str = "Maximum call stack size exceeded";

/// The address of the tag that JS exceptions are thrown with, allocated on first use.
pub(super) fn js_tag(ctx: &mut Ctx) -> usize {
    let ws = ctx.host_mut::<WasmStore>().expect("wasm store");
    *ws.js_tag.get_or_insert_with(|| ws.store.alloc_tag(&[ValType::ExternRef]))
}

pub(super) fn tag_object(ctx: &mut Ctx, addr: usize) -> Value {
    entity_object(ctx, Kind::Tag, addr, |addr| api::TagObject { addr })
}

pub(super) fn new_tag(ctx: &mut Ctx, descriptor: &Value) -> OpResult<usize> {
    if !matches!(descriptor, Value::Obj(_)) {
        return Err(type_error("WebAssembly.Tag(): Argument 0 must be a tag type"));
    }
    let parameters = field(ctx, descriptor, "parameters")?;
    if !matches!(parameters, Value::Obj(_)) {
        return Err(type_error("WebAssembly.Tag(): Argument 0 must be a tag type with 'parameters'"));
    }
    let mut index = 0;
    let params = ctx.convert_iterable(&parameters, MAX_PARAMS, |ctx, name| {
        let ty = match &*ctx.coerce_string(&name).map_err(thrown)? {
            "i32" => ValType::I32,
            "i64" => ValType::I64,
            "f32" => ValType::F32,
            "f64" => ValType::F64,
            "v128" => ValType::V128,
            "anyfunc" => ValType::FuncRef,
            "externref" => ValType::ExternRef,
            "anyref" => ValType::AnyRef,
            "eqref" => ValType::EqRef,
            "exnref" => ValType::ExnRef,
            _ => {
                return Err(type_error(format!(
                    "WebAssembly.Tag(): Argument 0 parameter type at index #{index} must be a value type"
                )))
            }
        };
        index += 1;
        Ok(ty)
    })?;
    let ws = ctx.host_mut::<WasmStore>().expect("wasm store");
    Ok(ws.store.alloc_tag(&params))
}

/// The most parameters a tag may have (V8's `kV8MaxWasmFunctionParams`).
const MAX_PARAMS: usize = 1000;

/// ToWebAssemblyValue: unlike `js_to_val`, a failed numeric conversion throws.
fn to_wasm(ctx: &mut Ctx, value: &Value, ty: ValType) -> OpResult<Val> {
    match ty {
        ValType::I32 | ValType::F32 | ValType::F64 => {
            number(ctx, value).and_then(|n| js_to_val(ctx, &Value::Num(n), ty))
        }
        ValType::I64 if value.bigint_as_i64().is_none() => {
            // Storing into a BigInt64Array element is the engine's ToBigInt64.
            let buffer = ctx.make_array_buffer_from(vec![0; 8]);
            let cell = ctx.new_typed_array_view(TaKind::I64, &buffer, 0, 1).map_err(thrown)?;
            ctx.member_set(&cell, "0", value.clone()).map_err(thrown)?;
            let value = field(ctx, &cell, "0")?;
            js_to_val(ctx, &value, ty)
        }
        _ => js_to_val(ctx, value, ty),
    }
}

/// What `new WebAssembly.Exception` returns.
pub(super) struct NewException(api::ExceptionObject);

impl CtorRet<JsHost, api::ExceptionObject> for NewException {
    fn into_ctor(self, cx: &<JsHost as lumen_bind::Host>::Cx<'_>) -> Result<Value, Value> {
        let args = Rc::clone(&self.0.args);
        let instance = <JsHost as lumen_bind::Host>::construct(cx, self.0)?;
        <JsHost as lumen_bind::Host>::with_ctx(cx, |ctx: &mut Ctx| trace_payload(ctx, &instance, &args))?;
        Ok(instance)
    }
}

pub(super) fn new_exception(
    ctx: &mut Ctx,
    tag: usize,
    payload: &Value,
    options: &Value,
) -> OpResult<NewException> {
    if tag == js_tag(ctx) {
        return Err(type_error(
            "WebAssembly.Exception(): Argument 0 cannot be WebAssembly.JSTag",
        ));
    }
    if !matches!(payload, Value::Obj(_)) {
        return Err(type_error(
            "WebAssembly.Exception(): Exception values must be an iterable object",
        ));
    }
    let values = ctx.iterable_to_list(payload, usize::MAX)?;
    let trace_stack = match options {
        Value::Undefined | Value::Null => false,
        Value::Obj(_) => {
            let trace = field(ctx, options, "traceStack")?;
            ctx.to_boolean(&trace)
        }
        _ => return Err(type_error("WebAssembly.Exception(): Argument 2 is not an object")),
    };
    let params = tag_params(ctx, tag);
    if values.len() != params.len() {
        return Err(type_error(
            "WebAssembly.Exception(): Number of exception values does not match signature length",
        ));
    }
    let mut args = Vec::with_capacity(params.len());
    for (value, &ty) in values.iter().zip(params.iter()) {
        args.push(to_wasm(ctx, value, ty)?);
    }
    let stack = if trace_stack {
        let error = ctx.make_error("Error", "");
        Some(field(ctx, &error, "stack")?).filter(|stack| matches!(stack, Value::Str(_)))
    } else {
        None
    };
    Ok(NewException(api::ExceptionObject { tag, args: args.into(), stack }))
}

/// `Object.prototype.toString` names these interfaces with their namespace.
pub(super) fn qualify_string_tags(ctx: &mut Ctx) -> OpResult<()> {
    let Some(key) = ctx.well_known_symbol("toStringTag") else { return Ok(()) };
    for (constructor, name) in [
        (ctx.class_constructor::<api::TagObject>(), "WebAssembly.Tag"),
        (ctx.class_constructor::<api::ExceptionObject>(), "WebAssembly.Exception"),
    ] {
        let prototype = field(ctx, &constructor, "prototype")?;
        let descriptor = ctx.plain_object(&[
            ("value", Value::str(name)),
            ("writable", Value::Bool(false)),
            ("enumerable", Value::Bool(false)),
            ("configurable", Value::Bool(true)),
        ]);
        ctx.define_property_value(&prototype, key.clone(), &descriptor).map_err(thrown)?;
    }
    Ok(())
}

fn tag_params(ctx: &mut Ctx, tag: usize) -> Rc<[ValType]> {
    let ws = ctx.host_mut::<WasmStore>().expect("wasm store");
    ws.store.tags.get(tag).cloned().unwrap_or_default()
}

pub(super) fn exception_arg(
    ctx: &mut Ctx,
    exception: &api::ExceptionObject,
    tag: usize,
    index: &Value,
) -> OpResult<Value> {
    let index = u32_value(ctx, index, "WebAssembly.Exception.getArg(): Index")?;
    if exception.tag != tag {
        return Err(type_error(
            "WebAssembly.Exception.getArg(): First argument does not match the exception tag",
        ));
    }
    let Some(arg) = exception.args.get(index as usize) else {
        return Err(OpError::range_error(
            "WebAssembly.Exception.getArg(): Index out of range",
        ));
    };
    if !has_js_form(tag_params(ctx, tag)[index as usize]) {
        return Err(type_error(NO_JS_FORM));
    }
    Ok(val_to_js(ctx, arg))
}

/// Trace the JS values in an exception's payload from its object, so a payload that refers back to
/// the exception does not keep both alive.
fn trace_payload(ctx: &mut Ctx, object: &Value, args: &[Val]) -> Result<(), Value> {
    if args.iter().any(|arg| matches!(arg, Val::Extern(Value::Obj(_)))) {
        ctx.set_native_identity_owner::<api::ExceptionObject>(object)
            .map_err(|error| error.to_value(ctx))?;
    }
    Ok(())
}

impl NativeIdentityOwner for api::ExceptionObject {
    const TRACES_NATIVE_VALUES: bool = true;

    fn trace_native_identities(&self, _: u64, _: &mut dyn FnMut(&Value)) {}

    fn trace_native_values(&self, visit: &mut dyn FnMut(&Value)) {
        for arg in self.args.iter() {
            if let Val::Extern(value) = arg {
                visit(value);
            }
        }
    }
}

/// What JS throws for a call that ended with `abort`.
pub(super) fn abort_to_js(ctx: &mut Ctx, abort: Abort) -> Value {
    let exn = match abort {
        Abort::Trap(message) => {
            let error = error_value(ctx, api::RuntimeError, &message);
            return match ctx.define_native_private_value_slot(&error, TRAP_SLOT, Value::Bool(true)) {
                Ok(()) => error,
                Err(failure) => failure,
            };
        }
        Abort::Host(error) => return error,
        Abort::Throw(exn) => exn,
    };
    if let Some(object) = exn.object.get() {
        return object.clone();
    }
    if exn.tag == js_tag(ctx) {
        return exn.args.first().map_or(Value::Undefined, |thrown| val_to_js(ctx, thrown));
    }
    let object = ctx.new_instance(api::ExceptionObject {
        tag: exn.tag,
        args: Rc::clone(&exn.args),
        stack: None,
    });
    if let Err(failure) = trace_payload(ctx, &object, &exn.args) {
        return failure;
    }
    exn.object.get_or_init(|| object).clone()
}

/// What wasm sees of `error`, thrown by an imported function.
pub(super) fn js_to_abort(ctx: &mut Ctx, error: Value) -> Abort {
    if ctx.poll_interrupt_for_host().is_err() || uncatchable(ctx, &error) {
        return Abort::Host(error);
    }
    if let Some(data) = ctx.instance_data::<api::ExceptionObject>(&error) {
        let (tag, args) = (data.borrow().tag, Rc::clone(&data.borrow().args));
        return Abort::Throw(Exn::of_object(tag, args, error));
    }
    let tag = js_tag(ctx);
    match js_to_val(ctx, &error, ValType::ExternRef) {
        Ok(value) => Abort::Throw(Exn::new(tag, [value])),
        Err(_) => Abort::Host(error),
    }
}

/// Traps and stack overflows stay uncatchable for wasm after they pass through JS.
fn uncatchable(ctx: &mut Ctx, error: &Value) -> bool {
    if ctx.native_private_value_slot(error, TRAP_SLOT).is_some() {
        return true;
    }
    if !matches!(error, Value::Obj(_)) || !matches!(ctx.clone_brand(error), CloneBrand::Error) {
        return false;
    }
    // The engine does not mark the RangeError of a stack overflow, so its message identifies it. The
    // descriptor is read because a plain get could run a getter.
    let Ok(Value::Obj(message)) =
        ctx.reflect_get_own_property_descriptor(error, &Value::str("message"))
    else {
        return false;
    };
    let message = ctx.member_get(&Value::Obj(message), "value").unwrap_or_default();
    if !ctx.values_strict_equal(&message, &Value::str(STACK_OVERFLOW)) {
        return false;
    }
    let range_error = ctx.make_error("RangeError", "");
    ctx.values_strict_equal(&ctx.prototype_of(error), &ctx.prototype_of(&range_error))
}
