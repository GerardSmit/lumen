//! HTML exception reporting, shared by script evaluation and event dispatch.
use super::*;
use crate::realm_services::RealmServices;
use lumen_js::embed::{JsFunction, JsObject, OpError, OpResult};

#[derive(Clone)]
struct Reporter {
    realm: std::rc::Weak<DomRealm>,
    constructor: WeakValue,
    legacy_constructors: HashMap<&'static str, WeakValue>,
    console: Option<(WeakValue, WeakValue)>,
    active: Rc<Cell<bool>>,
}

pub(crate) fn install(ctx: &mut Ctx, realm: &Rc<DomRealm>) -> OpResult<()> {
    let global = ctx.global_object();
    let constructor = ctx.class_constructor::<lumen_host::events::ErrorEvent>();
    let mut legacy_constructors = HashMap::new();
    for name in [
        "DOMException",
        "BeforeUnloadEvent",
        "CompositionEvent",
        "CustomEvent",
        "DeviceMotionEvent",
        "DeviceOrientationEvent",
        "DragEvent",
        "FocusEvent",
        "HashChangeEvent",
        "KeyboardEvent",
        "MessageEvent",
        "MouseEvent",
        "StorageEvent",
        "TextEvent",
        "TouchEvent",
        "UIEvent",
    ] {
        if let Ok(constructor) = ctx.member_get(&global, name) {
            if constructor.is_callable() {
                legacy_constructors.insert(name, crate::realm_services::capture_realm_value(ctx, constructor)?);
            }
        }
    }
    let console = ctx.member_get(&global, "console").ok().and_then(|console| {
        let report = ctx.member_get(&console, "error").ok()?;
        JsFunction::from_value(report.clone())?;
        Some((crate::realm_services::capture_realm_value(ctx, console).ok()?,
            crate::realm_services::capture_realm_value(ctx, report).ok()?))
    });
    let constructor = crate::realm_services::capture_realm_value(ctx, constructor)?;
    RealmServices::replace_current(
        ctx,
        Reporter {
            realm: Rc::downgrade(realm),
            constructor,
            legacy_constructors,
            console,
            active: Rc::new(Cell::new(false)),
        },
    );
    lumen_host::events::RealmPolicy::install(
        ctx,
        lumen_host::events::RealmPolicy {
            report: report_exception,
            dom_errors: true,
        },
    );
    let function = ctx.bound_function(&lumen_bind::FnItem::of::<report_error::Op>());
    ctx.member_set(&global, "reportError", function)
        .map_err(OpError::thrown)?;
    Ok(())
}

/// Share the realm's existing captured DOMException factory with DOM services.
pub(crate) fn dom_exception(ctx: &mut Ctx, name: &'static str, message: &str) -> OpError {
    let captured = RealmServices::<Reporter>::current(ctx)
        .and_then(|state| state.legacy_constructors.get("DOMException").and_then(WeakValue::upgrade));
    make_dom_exception(ctx, captured, name, message)
}

pub(crate) fn make_dom_exception(
    ctx: &mut Ctx, captured: Option<Value>, name: &'static str, message: &str,
) -> OpError {
    let constructor = captured
        .or_else(|| {
            let global = ctx.global_object();
            ctx.get_member(&global, "DOMException")
                .ok()
                .filter(Value::is_callable)
        });
    let exception = constructor
        .filter(|constructor| constructor.is_callable())
        .and_then(|constructor| {
            ctx.construct_value(constructor, &[Value::str(message), Value::str(name)])
                .ok()
        });
    match exception {
        Some(value) => OpError::thrown(value),
        None => OpError::new(name, message.to_owned()),
    }
}

#[lumen_bind::op(name = "reportError")]
fn report_error(ctx: &mut Ctx, exception: Value) {
    report_exception(ctx, exception);
}

pub(crate) fn create_legacy_event(ctx: &mut Ctx, interface: &str) -> OpResult<Value> {
    let name = match interface.to_ascii_lowercase().as_str() {
        "event" | "events" | "htmlevents" | "svgevents" => "Event",
        "beforeunloadevent" => "BeforeUnloadEvent",
        "compositionevent" => "CompositionEvent",
        "customevent" => "CustomEvent",
        "devicemotionevent" => "DeviceMotionEvent",
        "deviceorientationevent" => "DeviceOrientationEvent",
        "dragevent" => "DragEvent",
        "focusevent" => "FocusEvent",
        "hashchangeevent" => "HashChangeEvent",
        "keyboardevent" => "KeyboardEvent",
        "messageevent" => "MessageEvent",
        "mouseevent" | "mouseevents" => "MouseEvent",
        "storageevent" => "StorageEvent",
        "textevent" => "TextEvent",
        "touchevent" => "TouchEvent",
        "uievent" | "uievents" => "UIEvent",
        _ => {
            return Err(dom_exception(
                ctx,
                "NotSupportedError",
                "unknown legacy event interface",
            ));
        }
    };
    if name == "Event" {
        let event = DomEvent::legacy_uninitialized();
        return Ok(ctx.new_instance(event));
    }
    let constructor = RealmServices::<Reporter>::current(ctx)
        .and_then(|state| state.legacy_constructors.get(name).and_then(WeakValue::upgrade))
        .ok_or_else(|| dom_exception(ctx, "NotSupportedError", "event interface is not exposed"))?;
    let event = ctx
        .construct(constructor, &[Value::str("")])
        .map_err(lumen_js::embed::abrupt_value)
        .map_err(OpError::thrown)?;
    events::mark_event_uninitialized(ctx, &event)?;
    Ok(event)
}

/// Reporting an exception must not become an exception from dispatchEvent.
pub(crate) fn report_exception(ctx: &mut Ctx, exception: Value) {
    let _=report_browser_exception(ctx,exception);
}

/// None means this reporting global has no native HTML reporter. Once present,
/// browser reporting (including recursive/default reports) owns the exception.
pub(crate) fn report_browser_exception(ctx: &mut Ctx, exception: Value)->Option<bool> {
    let Some(reporter) = RealmServices::<Reporter>::current(ctx) else {
        return None;
    };
    let mut not_handled = true;
    if !reporter.active.replace(true) {
        let result = (|| -> OpResult<bool> {
            let Some(realm) = reporter.realm.upgrade() else {
                return Ok(true);
            };
            let window = realm
                .window_wrapper
                .borrow()
                .as_ref()
                .and_then(WeakValue::upgrade)
                .ok_or_else(|| OpError::new("InvalidStateError", "Window is unavailable"))?;
            let message_value = match &exception {
                Value::Obj(_) => ctx
                    .member_get(&exception, "message")
                    .unwrap_or(Value::Undefined),
                _ => exception.clone(),
            };
            let message = if matches!(message_value, Value::Undefined) {
                "Uncaught exception".to_owned()
            } else {
                ctx.coerce_string(&message_value)
                    .map(|value| value.to_string())
                    .unwrap_or_else(|_| "Uncaught exception".into())
            };
            let options = ctx.new_object_with_proto(&Value::Null);
            for (key, value) in [
                ("cancelable", Value::Bool(true)),
                ("message", Value::str(&message)),
                ("filename", Value::str(&realm.base_url())),
                ("lineno", Value::Num(0.0)),
                ("colno", Value::Num(0.0)),
                ("error", exception.clone()),
            ] {
                ctx.member_set(&options, key, value)
                    .map_err(OpError::thrown)?;
            }
            let event = ctx
                .construct(
                    reporter.constructor.upgrade().ok_or_else(|| OpError::new("InvalidStateError", "ErrorEvent realm is unavailable"))?,
                    &[Value::str("error"), options],
                )
                .map_err(lumen_js::embed::abrupt_value)
                .map_err(OpError::thrown)?;
            let event = JsObject::from_value(event)
                .ok_or_else(|| OpError::type_error("ErrorEvent object required"))?;
            events::dispatch_user_agent_event(ctx, lumen_bind::This(window), event)
        })();
        reporter.active.set(false);
        if let Ok(allowed) = result {
            not_handled = allowed;
        }
    }
    if not_handled {
        if let Some((console, report)) = reporter.console.as_ref().and_then(|(console, report)|
            Some((console.upgrade()?, JsFunction::from_value(report.upgrade()?)?))) {
            let _ = report.call(ctx, console, &[exception]);
        }
    }
    Some(!not_handled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_runtime::Runtime;

    const THROWING_LISTENER: &str = r#"
        (() => {
          const reported = [];
          const original = new Error('realm marker');
          window.addEventListener('error', event => reported.push(event), { once: true });
          const target = document.createElement('div');
          target.addEventListener('probe', () => { throw original; });
          target.dispatchEvent(new Event('probe'));
          return reported.length === 1 && reported[0] instanceof ErrorEvent &&
            reported[0].message === 'realm marker' && reported[0].error === original;
        })()
    "#;

    #[test]
    fn exception_reporting_uses_the_active_host_realms_reporter() {
        let mut runtime = Runtime::new();
        let engine = runtime.engine();
        let ctx = engine.ctx();
        crate::install(ctx, "<main></main>", 64).expect("install parent document");
        let parent = ctx.global_object();
        let parent_realm = ctx.current_host_realm();
        let parent_result = ctx
            .with_host_realm(&parent_realm, |ctx| {
                ctx.eval_in_realm(&parent, THROWING_LISTENER)
            })
            .ok()
            .expect("enter registered parent realm");
        assert!(matches!(parent_result, Ok(Value::Bool(true))));

        let child = ctx.create_host_realm();
        let child_global = child.global();
        ctx.with_host_realm(&child, |ctx| {
            crate::install(ctx, "<main></main>", 64).expect("install child document");
            let child_realm = ctx.current_host_realm();
            let child_result = ctx
                .with_host_realm(&child_realm, |ctx| {
                    ctx.eval_in_realm(&child_global, THROWING_LISTENER)
                })
                .ok()
                .expect("enter registered child realm");
            assert!(matches!(child_result, Ok(Value::Bool(true))));
        })
        .ok()
        .expect("enter child realm");

        let parent_realm = ctx.current_host_realm();
        let parent_result = ctx
            .with_host_realm(&parent_realm, |ctx| {
                ctx.eval_in_realm(&parent, THROWING_LISTENER)
            })
            .ok()
            .expect("re-enter registered parent realm");
        assert!(matches!(parent_result, Ok(Value::Bool(true))));
    }
}
