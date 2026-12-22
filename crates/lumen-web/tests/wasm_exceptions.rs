//! WebAssembly exceptions at the JS boundary: the `Tag`, `Exception` and `JSTag` objects, and
//! exceptions that pass between JS and wasm, in both encodings, natively and interpreted.

/// A small assembler, and `check(name, condition)`, which collects the names of failed checks.
const PRELUDE: &str = r#"
    const { Module, Instance, Tag, Exception, JSTag, RuntimeError, CompileError, LinkError } = WebAssembly;
    const I32 = 0x7f, I64 = 0x7e, F32 = 0x7d, F64 = 0x7c, EXTERN = 0x6f, EXN = 0x69, VOID = 0x40;
    const BLOCK = 2, END = 0x0b, CALL = 0x10, ADD = 0x6a, RETURN = 0x0f;
    const TRY = 6, CATCH = 7, THROW = 8, RETHROW = 9, THROW_REF = 0x0a, DELEGATE = 0x18, CATCH_ALL = 0x19;
    const TRY_TABLE = 0x1f;
    const get = i => [0x20, i], num = n => [0x41, n & 0x7f];
    const leb = n => n < 128 ? [n] : [n & 0x7f | 0x80, ...leb(n >> 7)];
    const vec = items => [...leb(items.length), ...items.flat(9)];
    const name = s => vec(Array.from(s, c => c.charCodeAt(0)));
    const section = (id, items) => items.length ? [id, ...leb(vec(items).length), ...vec(items)] : [];
    // `imports`: [name, "func", params, results] or [name, "tag", params]; `funcs`: [params, results, ...code].
    // Functions are exported as f0, f1, ... and defined tags as t0, t1, ...
    function bytes({ imports = [], tags = [], funcs = [], start = [] }) {
        const types = [];
        const type = (params, results) => types.push([0x60, ...vec(params), ...vec(results)]) - 1;
        const count = kind => imports.filter(i => i[1] === kind).length;
        const importItems = imports.map(([n, kind, params, results = []]) =>
            [name('m'), name(n), kind === 'func' ? [0] : [4, 0], type(params, results)]);
        const tagItems = tags.map(params => [0, type(params, [])]);
        const funcItems = funcs.map(([params, results]) => [type(params, results)]);
        const exports = [
            ...funcs.map((_, i) => [name('f' + i), 0, count('func') + i]),
            ...tags.map((_, i) => [name('t' + i), 4, count('tag') + i]),
        ];
        const bodies = funcs.map(([, , ...code]) => { const b = [0, ...code.flat(9), END]; return [...leb(b.length), b]; });
        return new Uint8Array([
            0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...section(1, types), ...section(2, importItems), ...section(3, funcItems), ...section(13, tagItems),
            ...section(7, exports), ...(start.length ? [8, 1, ...start] : []), ...section(10, bodies),
        ]);
    }
    const instance = (description, m = {}) => new Instance(new Module(bytes(description)), { m }).exports;
    const failures = [];
    const check = (label, condition) => { if (condition !== true) failures.push(label); };
    const caught = f => { try { f(); } catch (error) { return error; } return 'nothing thrown'; };
    const throws = (label, type, f) => { const e = caught(f); check(`${label} (${String(e)})`, e instanceof type); };
    // Runs import 0 with every exception caught: -1 for a caught one, 0 otherwise.
    const CATCH_EVERYTHING = {
        legacy: [TRY, I32, CALL, 0, num(0), CATCH_ALL, num(-1), END],
        table: [BLOCK, VOID, TRY_TABLE, VOID, 1, 2, 0, CALL, 0, END, num(0), RETURN, END, num(-1)],
    };
"#;

fn check(body: &'static str) {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let mut engine = lumen_js::Engine::new();
            lumen_host::install(&mut engine, &[lumen_web::extension()]);
            let script = format!("{PRELUDE}\n{body}\nfailures.join('; ')");
            match engine.eval(&script, false).expect("parse the script") {
                lumen_js::Completion::Value(failures) => {
                    assert!(failures.is_empty(), "failed: {failures}")
                }
                lumen_js::Completion::Throw { name, message } => panic!("{name}: {message}"),
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn tag_and_exception_objects_check_their_arguments() {
    check(
        r#"
            const tag = new Tag({ parameters: ['i32', 'i64', 'externref'] });
            const payload = {}, e = new Exception(tag, [1.9, -5n, payload]);
            check('is', e.is(tag) && !e.is(JSTag) && !e.is(new Tag({ parameters: ['i32', 'i64', 'externref'] })));
            check('getArg', e.getArg(tag, 0) === 1 && e.getArg(tag, 1) === -5n && e.getArg(tag, 2) === payload);
            check('toString', String(tag) === '[object WebAssembly.Tag]' && String(e) === '[object WebAssembly.Exception]');
            check('not an Error', !(e instanceof Error) && tag.type === undefined);
            check('stack', e.stack === undefined && typeof new Exception(tag, [1, 1n, 1], { traceStack: true }).stack === 'string');
            check('lengths', Tag.length === 1 && Exception.length === 1 && Exception.prototype.is.length === 1 && Exception.prototype.getArg.length === 2);
            throws('index out of range', RangeError, () => e.getArg(tag, 3));
            throws('negative index', TypeError, () => e.getArg(tag, -1));
            throws('wrong tag', TypeError, () => e.getArg(JSTag, 0));
            throws('receiver', TypeError, () => Exception.prototype.is.call({}, tag));
            for (const parameters of [undefined, 5, ['i33'], ['funcref']]) throws(`parameters ${parameters}`, TypeError, () => new Tag({ parameters }));
            throws('no descriptor', TypeError, () => new Tag());
            throws('Tag without new', TypeError, () => Tag({ parameters: [] }));
            throws('not a tag', TypeError, () => new Exception({}, []));
            throws('no payload', TypeError, () => new Exception(tag));
            throws('payload count', TypeError, () => new Exception(tag, [1, 1n]));
            throws('i64 from a number', TypeError, () => new Exception(tag, [1, 1, 1]));
            throws('options', TypeError, () => new Exception(tag, [1, 1n, 1], 5));
            check('conversion errors pass', caught(() => new Exception(tag, [{ valueOf() { throw 'v'; } }, 1n, 1])) === 'v');
            throws('JSTag exception', TypeError, () => new Exception(JSTag, [1]));
            throws('v128 payload', TypeError, () => new Exception(new Tag({ parameters: ['v128'] }), [1]));
            const d = Object.getOwnPropertyDescriptor(WebAssembly, 'JSTag');
            check('JSTag', JSTag instanceof Tag && !d.writable && !d.enumerable && d.configurable && WebAssembly.JSTag === JSTag);
        "#,
    );
}

#[test]
fn tags_are_imported_and_exported_with_one_identity() {
    check(
        r#"
            const description = { imports: [['t', 'tag', [I32]]], tags: [[I64]], funcs: [[[], [], num(3), THROW, 0]] };
            const module = new Module(bytes(description));
            check('imports()', JSON.stringify(Module.imports(module)) === '[{"module":"m","name":"t","kind":"tag"}]');
            check('exports()', JSON.stringify(Module.exports(module)[1]) === '{"name":"t0","kind":"tag"}');
            const t = new Tag({ parameters: ['i32'] });
            const a = instance(description, { t }), b = instance(description, { t });
            check('exported tags', a.t0 instanceof Tag && a.t0 === a.t0 && a.t0 !== b.t0);
            check('thrown with the imported tag', caught(a.f0).getArg(t, 0) === 3);
            const again = instance({ imports: [['t', 'tag', [I64]]], funcs: [[[], [], 0x42, 9, THROW, 0]] }, { t: a.t0 });
            check('passed on', caught(again.f0).getArg(a.t0, 0) === 9n);
            for (const wrong of [undefined, {}, new Tag({ parameters: ['i64'] }), JSTag]) {
                throws('wrong tag import', LinkError, () => instance(description, { t: wrong }));
            }
            throws('invalid module', CompileError, () => new Module(bytes({ funcs: [[[], [], THROW, 0]] })));
        "#,
    );
}

#[test]
fn wasm_exceptions_reach_js_with_their_payload() {
    check(
        r#"
            const x = instance({ tags: [[I32, I64, F32, F64, EXTERN]], funcs: [
                [[I32, I64, F32, F64, EXTERN], [], get(0), get(1), get(2), get(3), get(4), THROW, 0],
            ] });
            for (const value of [{}, null, undefined, 's', 4]) {
                const e = caught(() => x.f0(-7, 2n ** 63n, 0.5, NaN, value));
                check('an Exception', e instanceof Exception && e.is(x.t0) && e.stack === undefined);
                const args = [0, 1, 2, 3, 4].map(i => e.getArg(x.t0, i));
                check(`payload ${String(value)}`, args[0] === -7 && args[1] === -(2n ** 63n) && args[2] === 0.5 && args[3] !== args[3] && args[4] === value);
            }
            const start = { tags: [[]], funcs: [[[], [], THROW, 0]], start: [0] };
            check('start function', caught(() => instance(start)) instanceof Exception);
        "#,
    );
}

#[test]
fn js_exceptions_run_catch_all_and_match_the_js_tag() {
    check(
        r#"
            const imports = [['f', 'func', [], []], ['js', 'tag', [EXTERN]]];
            const object = {}, thrown = [object, 5, 'text', null, undefined, new TypeError('x'), new RuntimeError('made by JS')];
            for (const value of thrown) {
                const f = () => { throw value; };
                const legacy = instance({ imports, funcs: [
                    [[], [I32], CATCH_EVERYTHING.legacy],
                    [[], [EXTERN], TRY, EXTERN, CALL, 0, 0xd0, EXTERN, CATCH, 0, END],
                    [[], [], TRY, VOID, CALL, 0, CATCH_ALL, RETHROW, 0, END],
                    [[], [], TRY, VOID, CALL, 0, DELEGATE, 0],
                ] }, { f, js: JSTag });
                const table = instance({ imports, funcs: [
                    [[], [I32], CATCH_EVERYTHING.table],
                    [[], [EXTERN], BLOCK, EXTERN, TRY_TABLE, VOID, 1, 0, 0, 0, CALL, 0, END, 0xd0, EXTERN, END],
                    [[], [], BLOCK, EXN, TRY_TABLE, VOID, 1, 3, 0, CALL, 0, END, RETURN, END, THROW_REF],
                    [[], [], CALL, 0],
                ] }, { f, js: JSTag });
                for (const [encoding, x] of Object.entries({ legacy, table })) {
                    const label = `${encoding} ${String(value)}`;
                    check(`${label}: catch_all`, x.f0() === -1);
                    check(`${label}: JSTag`, x.f1() === value);
                    check(`${label}: rethrown`, caught(x.f2) === value && caught(x.f3) === value);
                }
            }
            const own = new Exception(new Tag({ parameters: [] }), []);
            const js = instance({ imports, funcs: [[[], [EXTERN], TRY, EXTERN, CALL, 0, 0xd0, EXTERN, CATCH, 0, END]] }, { f() { throw own; }, js: JSTag });
            check('JSTag does not match an Exception', caught(js.f0) === own);
            const thrower = instance({ imports: [['js', 'tag', [EXTERN]]], funcs: [[[EXTERN], [], get(0), THROW, 0]] }, { js: JSTag });
            check('wasm throws a JS value', caught(() => thrower.f0(object)) === object && caught(() => thrower.f0(5)) === 5);
        "#,
    );
}

#[test]
fn an_exception_keeps_its_object_through_wasm_and_js() {
    check(
        r#"
            const tag = new Tag({ parameters: ['i32'] }), e = new Exception(tag, [41]);
            e.note = 'kept';
            const x = instance({ imports: [['f', 'func', [], []], ['t', 'tag', [I32]]], funcs: [
                [[], [], CALL, 0],
                [[], [], TRY, VOID, CALL, 0, CATCH_ALL, RETHROW, 0, END],
                [[], [I32], TRY, I32, CALL, 0, num(0), CATCH, 0, num(1), ADD, END],
            ] }, { f() { throw e; }, t: tag });
            check('same object', caught(x.f0) === e && caught(x.f1) === e && e.note === 'kept');
            check('caught by its tag', x.f2() === 42);

            const thrower = instance({ tags: [[]], funcs: [[[], [], THROW, 0]] });
            let seen;
            const pass = instance({ imports: [['f', 'func', [], []]], funcs: [[[], [], TRY, VOID, CALL, 0, CATCH_ALL, RETHROW, 0, END]] }, {
                f() { try { thrower.f0(); } catch (error) { seen = error; throw error; } },
            });
            check('round trip', caught(pass.f0) === seen && seen.is(thrower.t0));
        "#,
    );
}

#[test]
fn traps_and_stack_overflows_are_not_caught() {
    check(
        r#"
            const trap = instance({ funcs: [[[], [], 0]] });
            const overflow = () => 1 + overflow();
            const cases = {
                trap: [() => trap.f0(), RuntimeError],
                'rethrown trap': [() => { try { trap.f0(); } catch (error) { throw error; } }, RuntimeError],
                'stack overflow': [overflow, RangeError],
            };
            for (const [label, [f, type]] of Object.entries(cases)) for (const [encoding, code] of Object.entries(CATCH_EVERYTHING)) {
                const x = instance({ imports: [['f', 'func', [], []]], funcs: [[[], [I32], code]] }, { f });
                throws(`${encoding} ${label}`, type, x.f0);
            }
        "#,
    );
}

#[test]
fn exceptions_pass_hot_native_code_and_nested_instances() {
    check(
        r#"
            // f0 throws multiples of 4 from tag 0 and calls JS otherwise; f1 has no handler, so it
            // can be native; f2 catches.
            const x = instance({ imports: [['f', 'func', [I32], [I32]]], tags: [[I32]], funcs: [
                [[I32], [I32], get(0), num(3), 0x71, 0x45, 0x04, VOID, get(0), THROW, 0, END, get(0), CALL, 0],
                [[I32], [I32], get(0), CALL, 1, num(1), ADD],
                [[I32], [I32], TRY, I32, get(0), CALL, 2, CATCH, 0, num(-1), 0x6c, CATCH_ALL, num(-9), END],
            ] }, { f(n) { if (n % 5 === 0) throw new Error('five'); return n; } });
            let sum = 0, want = 0;
            for (let i = 1; i <= 2000; i++) {
                sum += x.f2(i);
                want += i % 4 === 0 ? -i : i % 5 === 0 ? -9 : i + 1;
            }
            check(`hot sum ${sum}, want ${want}`, sum === want);
            check('uncaught through native code', caught(() => x.f1(8)).getArg(x.t0, 0) === 8);
            check('a JS error through native code', caught(() => x.f1(5)).message === 'five');

            // An import calls back into the running instance.
            const nested = instance({ imports: [['f', 'func', [I32], [I32]]], tags: [[I32]], funcs: [
                [[I32], [I32], TRY, I32, get(0), CALL, 0, CATCH, 0, num(1), ADD, END],
                [[I32], [], get(0), THROW, 0],
            ] }, { f(n) { if (n === 0) nested.f1(100); return nested.f0(n - 1) * 2; } });
            check('nested', nested.f0(4) === 1616);
        "#,
    );
}

/// The import runs until the host stops the script. Were that caught by wasm, `f0` would return a
/// result, which the second script would see.
#[test]
fn a_stopped_script_is_not_caught() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    for encoding in ["legacy", "table"] {
        let flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::Relaxed);
        });
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let mut engine = lumen_js::Engine::new();
                lumen_host::install(&mut engine, &[lumen_web::extension()]);
                engine.set_interrupt(Arc::clone(&flag));
                let script = format!(
                    "{PRELUDE}
                    const f = () => {{ for (;;) {{}} }};
                    const x = instance({{ imports: [['f', 'func', [], []]],
                        funcs: [[[], [I32], CATCH_EVERYTHING.{encoding}]] }}, {{ f }});
                    var result = 'none';
                    result = x.f0();"
                );
                let stopped = engine.eval(&script, false).expect("parse the script");
                assert!(matches!(stopped, lumen_js::Completion::Throw { .. }));
                flag.store(false, Ordering::Relaxed);
                match engine.eval("result", false).expect("parse the script") {
                    lumen_js::Completion::Value(result) => assert_eq!(result, "none", "{encoding}"),
                    lumen_js::Completion::Throw { name, message } => panic!("{name}: {message}"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
