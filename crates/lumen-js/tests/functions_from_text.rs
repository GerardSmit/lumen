//! Generators and asynchronous functions whose text is run as code, and waits for shared memory.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{engines, run};

/// Run `source` and read `log` when nothing is left to do.
fn check(source: &str, expected: &str) {
    for (name, mut engine) in engines() {
        run(&mut engine, source);
        assert_eq!(run(&mut engine, "log.join('|')"), expected, "{name}");
    }
}

#[test]
fn a_generator_from_text_suspends() {
    check(
        "var log = [];
         const Generator = Object.getPrototypeOf(function* () {}).constructor;
         const g = new Generator('a', 'b = a * 2', 'const got = yield a; yield got + b; return arguments.length;');
         const it = g(3);
         log.push(it.next().value, it.next(10).value, it.next().value, it.next().done, g.length);
         function scope() { let own = 5; return eval('(function* () { yield own; own++; yield own; })()'); }
         log.push([...scope()].join());
         const o = { m: eval('(function* () { yield this === o; yield new.target; })') };
         log.push([...o.m()].join());
         with ({ w: 3 }) { var under = eval('(function* () { yield w; })'); }
         log.push(under().next().value);
         try { new (eval('(function* () {})'))(); } catch (e) { log.push(e.name); }",
        "3|16|1|true|1|5,6|true,|3|TypeError",
    );
}

#[test]
fn an_asynchronous_function_from_text_waits() {
    check(
        "var log = [];
         const Async = Object.getPrototypeOf(async function () {}).constructor;
         const AsyncGenerator = Object.getPrototypeOf(async function* () {}).constructor;
         new Async('p', 'try { return await p; } catch (e) { return \"caught \" + e; } finally { log.push(\"finally\"); }')(Promise.reject(1)).then(v => log.push(v));
         (async () => { for await (const v of new AsyncGenerator('n', 'for (let i = 0; i < n; i++) yield i;')(2)) log.push(v); })()
           .then(() => eval('var own = 7; async function outer(q) { const inner = async () => (await q) + own; return inner(); } outer(Promise.resolve(1)).then(v => log.push(\"outer \" + v))'));",
        "finally|caught 1|0|1|outer 8",
    );
}

#[test]
fn waits_end_in_the_order_of_their_ends() {
    check(
        "var log = [];
         const shared = new Int32Array(new SharedArrayBuffer(8));
         const wait = (name, ...a) => Atomics.waitAsync(shared, ...a).value.then(v => log.push(name + ' ' + v));
         wait('first', 0, 0);
         wait('second', 0, 0, 40);
         wait('third', 1, 0, 5);
         wait('fourth', 1, 0, 1e300);
         log.push(Atomics.notify(shared, 0, 1));
         wait('fifth', 0, 0, 80).then(() => log.push(Atomics.notify(shared, 0), Atomics.notify(shared, 1)));",
        "1|first ok|third timed-out|second timed-out|fifth timed-out|0|1|fourth ok",
    );
}

#[test]
fn a_repeat_count_can_be_larger_than_any_input() {
    check(
        "var log = [/a{99999999999999999999}/.test(''), /a{0,99999999999999999999}/.exec('aaa')[0], /^a{2,99999999999999999999}?$/.test('aaa')];
         try { new RegExp('a{99999999999999999999,2}'); } catch (e) { log.push(e.name); }
         log.push(Math.exp(1) === Math.E);",
        "false|aaa|true|SyntaxError|true",
    );
}
