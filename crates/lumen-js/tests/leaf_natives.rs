//! Natives that run no script are called by a short path: what they give and throw is what an
//! ordinary call gives and throws.

#[path = "support/tiers.rs"]
mod tiers;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn measure(s: &str) -> u32 {
        s.len() as u32
    }

    #[op]
    pub fn shout(s: &str) -> String {
        s.to_uppercase()
    }

    #[op]
    pub fn parse(s: &str) -> NativeResult<f64> {
        s.parse().map_err(|_| NativeError::value_error(format!("not a number: {s}")))
    }

    #[op(coerce)]
    pub fn number(x: f64) -> f64 {
        x
    }

    #[op(coerce)]
    pub fn text(s: &str) -> String {
        s.to_string()
    }
}

/// Runs `source`, which gives "ok" unless it throws, on every tier.
fn passes(source: &str) {
    for (name, mut engine) in tiers::engines() {
        assert!(engine.define_module::<leaf::Module>().is_ok());
        assert_eq!(tiers::run(&mut engine, source), "ok", "{name}");
    }
}

#[test]
fn leaf_calls_do_what_any_call_does() {
    passes(
        r#"
        const show = f => { try { return "ok " + String(f()); } catch (e) { return `${e.name}: ${e.message}`; } };
        const short = (f, x) => { const r = f(x); return r; };
        const dropped = (f, x) => { f(x); return "done"; };
        const method = x => { const r = leaf.parse(x); return r; };
        const cold = (f, x) => f.call(null, x);
        for (const [f, good, x, want] of [
            [leaf.measure, "a", "abc", "ok 3"],
            [leaf.measure, "a", 5, "TypeError"],
            [leaf.measure, "a", undefined, "TypeError"],
            [leaf.shout, "a", "abc", "ok ABC"],
            [leaf.shout, "a", {}, "TypeError"],
            [leaf.parse, "1", "2.5", "ok 2.5"],
            [leaf.parse, "1", "zz", "RangeError: not a number: zz"],
            [leaf.parse, "1", null, "TypeError"],
        ]) {
            for (let i = 0; i < 3000; i++) { short(f, good); dropped(f, good); method("1"); }
            const once = show(() => cold(f, x));
            if (!once.startsWith(want)) throw new Error(`${once} is not ${want}`);
            for (let i = 0; i < 3000; i++) {
                const often = show(() => short(f, x));
                if (often !== once) throw new Error(`${often} is not ${once}`);
                const thrown = show(() => dropped(f, x));
                if (thrown !== (once.startsWith("ok") ? "ok done" : once)) throw new Error(`${thrown} is not ${once}`);
                if (f === leaf.parse && show(() => method(x)) !== once) throw new Error(`method: ${show(() => method(x))}`);
            }
        }
        "ok"
        "#,
    );
}

#[test]
fn a_conversion_that_runs_script_works_and_passes_its_error_on() {
    passes(
        r#"
        const number = x => { const r = leaf.number(x); return r; };
        const text = x => { const r = leaf.text(x); return r; };
        for (let i = 0; i < 3000; i++) { number(1); text("a"); }
        let calls = 0;
        const seven = { valueOf() { calls++; return 7; } };
        const named = { toString() { calls++; return "named"; } };
        for (let i = 0; i < 3000; i++) {
            if (number(seven) !== 7) throw new Error("valueOf");
            if (text(named) !== "named") throw new Error("toString");
        }
        if (calls !== 6000) throw new Error(`${calls} conversions`);
        const boom = new Error("boom");
        const failing = { valueOf() { throw boom; }, toString() { throw boom; } };
        for (const f of [number, text]) {
            for (let i = 0; i < 3000; i++) {
                let caught;
                try { f(failing); } catch (e) { caught = e; }
                if (caught !== boom) throw new Error(`${f.name}: ${caught}`);
            }
        }
        "ok"
        "#,
    );
}

#[test]
fn the_stack_of_an_error_names_the_native_and_the_line() {
    passes(
        r#"
        function site(x, spread) {
            const r = spread ? leaf.parse(...[x]) : leaf.parse(x);
            return r;
        }
        const stack = (x, spread) => {
            try { site(x, spread); } catch (e) { return e.stack.replace(/:(\d+):\d+/g, ":$1"); }
            throw new Error("no error");
        };
        const check = () => {
            const short = stack("zz", false), ordinary = stack("zz", true);
            if (short !== ordinary) throw new Error(`${short}\nis not\n${ordinary}`);
            if (!short.includes("parse") || !/:3\b/.test(short)) throw new Error(short);
        };
        check();
        for (let i = 0; i < 3000; i++) { site("1", false); site("1", true); }
        for (let i = 0; i < 300; i++) check();
        "ok"
        "#,
    );
}

#[test]
fn an_interrupt_stops_a_loop_of_leaf_calls() {
    for body in ["const r = leaf.measure('a');", "leaf.measure('a');"] {
        for (name, mut engine) in tiers::engines() {
            assert!(engine.define_module::<leaf::Module>().is_ok());
            let stop = Arc::new(AtomicBool::new(false));
            engine.set_interrupt(stop.clone());
            let watchdog = std::thread::spawn({
                let stop = stop.clone();
                move || {
                    std::thread::sleep(Duration::from_millis(100));
                    stop.store(true, Ordering::SeqCst);
                }
            });
            let started = Instant::now();
            let _ = engine.eval(&format!("(function () {{ for (;;) {{ {body} }} }})()"), false);
            watchdog.join().unwrap();
            assert!(engine.is_terminated(), "{name} {body}");
            assert!(started.elapsed() < Duration::from_secs(5), "{name} {body}");
        }
    }
}
