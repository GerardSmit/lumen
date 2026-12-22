//! Modules with a top-level `await`, and natives that await, in every tier.

#[path = "support/tiers.rs"]
mod tiers;
use lumen_js::Completion;
use tiers::{engines, run};

/// Import the first of `files` and read `log` when nothing is left to do.
fn check(files: &'static [(&'static str, &'static str)], expected: &str) {
    for (name, mut engine) in engines() {
        engine.set_module_loader(|spec: &str, _: &str| {
            files.iter().find(|(k, _)| *k == spec).map(|(k, v)| (k.to_string(), v.to_string()))
        });
        let start = format!("var log = []; import('{}').then(m => log.push(Object.keys(m).join('+')), e => log.push('failed ' + e.message));", files[0].0);
        match engine.eval(&start, false).expect("evaluate") {
            Completion::Value(_) => {}
            Completion::Throw { name, message } => panic!("{name} {message}"),
        }
        assert_eq!(run(&mut engine, "log.join('|')"), expected, "{name}");
    }
}

#[test]
fn a_module_goes_on_after_what_it_waits_for() {
    check(
        &[
            (
                "main",
                "import { later, next } from 'dep';
                 log.push('main ' + later + next());
                 const f = () => next();
                 await null;
                 for await (const v of [Promise.resolve('x'), 'y']) log.push(v + f());
                 try { await Promise.reject(new Error('caught')); } catch (e) { log.push(e.message); }
                 { await using r = { async [Symbol.asyncDispose]() { log.push('disposed'); } }; log.push(typeof r); }
                 export const value = await import('dep').then(m => m.later);
                 export default await import('bad').catch(e => log.push(e.message));",
            ),
            ("dep", "let n = 0; export const next = () => ++n; export const later = await Promise.resolve('later'); log.push('dep');"),
            ("bad", "await null; throw new Error('bad module');"),
        ],
        "dep|main later1|x2|y3|caught|object|disposed|bad module|default+value",
    );
}

#[test]
fn a_waiting_module_keeps_its_place_in_stack_traces() {
    check(
        &[(
            "main",
            "const at = () => new Error('here').stack.split('\\n').slice(1, 3).map(l => l.match(/:\\d+:\\d+/)?.[0] ?? '?').join();
             log.push(at());
             await null;
             log.push(at());",
        )],
        ":1:18,:2:23|:1:18,:4:23|",
    );
}

#[test]
fn an_array_is_made_from_values_that_arrive_later() {
    check(
        &[(
            "main",
            "const show = (...a) => log.push(a.join());
             show(await Array.fromAsync([1, Promise.resolve(2)], async (x, k) => x * 10 + k));
             show(await Array.fromAsync({ length: 3, 0: Promise.resolve('a'), 2: 'c' }));
             show(await Array.fromAsync((async function* () { yield 1; yield 2; })()));
             class List { constructor(...a) { show('made', ...a); } }
             const list = await Array.fromAsync.call(List, [7]);
             show(list instanceof List, list[0], list.length);
             const source = (close, value) => ({ [Symbol.asyncIterator]() { return { next: async () => ({ value }), return: async () => { show(close); return {}; } }; } });
             await Array.fromAsync(source('closed', 1), () => { throw new Error('map'); }).catch(e => show(e.message));
             await Array.fromAsync(source('closed late', 1), async () => { throw new Error('later'); }).catch(e => show(e.message));
             await Array.fromAsync([Promise.reject(new Error('element'))]).catch(e => show(e.message));
             await Array.fromAsync([1], 1).catch(e => show(e.name));
             await Array.fromAsync(null).catch(e => show(e.name));",
        )],
        "10,21|a,,c|1,2|made|true,7,1|closed|map|closed late|later|element|TypeError|TypeError|",
    );
}

#[test]
fn nothing_constructs_an_asynchronous_function() {
    check(
        &[(
            "main",
            "async function a() { return new.target; }
             function* g() { yield new.target; }
             function F() { return (async () => new.target === F)(); }
             log.push(await a(), g().next().value, await new F(), await F());",
        )],
        "||true|false|",
    );
}
