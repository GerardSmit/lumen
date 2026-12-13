use crate::{Engine, Runtime};
use std::sync::Arc;
use std::time::{Duration, Instant};
use lumen_os::sched::Unpark;

struct Driver(Runtime);

pub(super) fn install(engine: &mut Engine) {
    let host = Arc::new(lumen_js::parallel::ThreadHost::with_turn(configure, turn));
    lumen_js::parallel::install(engine, host);
}

fn configure(engine: &mut Engine, unpark: Arc<dyn Unpark>) {
    let mut runtime = Runtime::new();
    runtime.set_completion_notify(unpark);
    std::mem::swap(engine, &mut runtime.engine);
    engine.ctx().op_state().put(Driver(runtime));
}

fn turn(engine: &mut Engine) -> Result<Option<Instant>, String> {
    let Some(Driver(mut runtime)) = engine.ctx().op_state().take::<Driver>() else {
        return Err("parallel runtime driver is unavailable".into());
    };
    std::mem::swap(engine, &mut runtime.engine);
    let status = runtime.run_until_idle();
    std::mem::swap(engine, &mut runtime.engine);
    engine.ctx().op_state().put(Driver(runtime));
    if status.halted {
        Err("parallel worker runtime halted".into())
    } else {
        let now = Instant::now();
        Ok(status.next_timer_ms.and_then(|ms| {
            Duration::try_from_secs_f64(ms.max(0.0) / 1000.0)
                .ok()
                .and_then(|delay| now.checked_add(delay))
        }))
    }
}
