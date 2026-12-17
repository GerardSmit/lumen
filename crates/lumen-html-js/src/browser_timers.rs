//! Browser timer settings and classic-script execution over the shared heap.
use super::*;

pub(crate) fn install(ctx: &mut Ctx) -> OpResult<()> {
    lumen_timers::install_browser(ctx, lumen_timers::BrowserHooks {
        capture, eligible, script: execute,
        report: |ctx, error| DomRealm::report_browser_exception(ctx, error).is_some(),
    })
}

fn capture(ctx: &mut Ctx, source: &str, repeat: bool) -> OpResult<Rc<lumen_js::ClassicScriptContext>> {
    let realm = window_globals::current_dom_realm(ctx)
        .ok_or_else(|| OpError::new("InvalidStateError", "Window timer settings unavailable"))?;
    realm.prepare_timer_string(ctx, source, repeat)?;
    Ok(ctx.current_classic_script_context().unwrap_or_else(|| Rc::new(lumen_js::ClassicScriptContext {
        base_url: realm.base_url(), credentials_mode: "same-origin".into(), ..Default::default()
    })))
}

fn eligible(ctx: &mut Ctx) -> bool {
    window_globals::current_dom_realm(ctx).is_some_and(|realm| {
        realm.has_browsing_context && !realm.lifecycle.sandboxed_automatic_features.get()
            && realm.browsing_context().is_some_and(|context| browsing_context::is_active_document(&context, &realm))
    })
}

fn execute(ctx: &mut Ctx, source: &str, context: Rc<lumen_js::ClassicScriptContext>) -> Result<(), Value> {
    let realm = window_globals::current_dom_realm(ctx)
        .ok_or_else(|| ctx.make_error("InvalidStateError", "Window timer settings unavailable"))?;
    realm.prepare_timer_compilation(ctx, source).map_err(|error| error.to_value(ctx))?;
    let _current = realm.enter_script(None);
    ctx.run_classic_script(source, context).map(|_| ()).map_err(lumen_js::embed::abrupt_value)
}
