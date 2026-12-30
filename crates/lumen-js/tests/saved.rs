//! What an engine saved goes on in another one.

#[path = "support/mode.rs"]
mod mode;

use lumen_bind::{register_stored, NativeError, NativeResult, Stored};
use lumen_common::native::Data;
use lumen_js::embed::{Ctx, Value};
use lumen_js::{Completion, Engine};
use mode::Mode;

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap();
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

/// `None` is an engine as it comes.
const MODES: &[Option<Mode>] = &[
    None,
    Some(Mode::Bytecode),
    #[cfg(feature = "jit")]
    Some(Mode::Hot),
    #[cfg(feature = "jit")]
    Some(Mode::Eager),
    Some(Mode::Interp),
];

fn made(mode: &Option<Mode>) -> Engine {
    mode.map_or_else(Engine::new, |mode| mode.engine(1))
}

fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source, false) {
        Ok(Completion::Value(text)) => text,
        Ok(Completion::Throw { name, message }) => panic!("{name}: {message}\nin {source}"),
        Err(error) => panic!("{} in {source}", error.message),
    }
}

/// `then` gives `expected` where `first` ran, also when that was in another engine, and in another one before that.
#[track_caller]
fn same(first: &str, then: &str, expected: &str) {
    same_in(MODES, first, then, expected);
}

/// [`same`] without the engine that compiles nothing. There, generators and async functions have a native stack, and
/// the texts of tagged templates are only known by their place in the syntax tree.
#[track_caller]
fn same_compiled(first: &str, then: &str, expected: &str) {
    same_in(&MODES[..MODES.len() - 1], first, then, expected);
}

#[track_caller]
fn same_in(modes: &'static [Option<Mode>], first: &str, then: &str, expected: &str) {
    let at = std::panic::Location::caller();
    let (first, then, expected) = (first.to_owned(), then.to_owned(), expected.to_owned());
    on_big_stack(move || {
        for mode in modes {
            let mut engine = made(mode);
            run(&mut engine, &first);
            let state = engine.save_state(&[]).unwrap_or_else(|e| panic!("{e} ({mode:?}, {at})"));
            assert_eq!(run(&mut engine, &then), expected, "where it ran first ({mode:?}, {at})");
            let mut second = made(mode);
            second.restore_state(&state).unwrap_or_else(|e| panic!("{e} ({mode:?}, {at})"));
            let again = second.save_state(&[]).unwrap_or_else(|e| panic!("again: {e} ({mode:?}, {at})"));
            assert_eq!(run(&mut second, &then), expected, "in the second engine ({mode:?}, {at})");
            let mut third = made(mode);
            run(&mut third, "globalThis.other = [1]; Array.prototype.gone = 1; let mine = 5");
            third.restore_state(&again).unwrap_or_else(|e| panic!("{e} ({mode:?}, {at})"));
            assert_eq!(run(&mut third, "typeof other + [].gone + typeof mine"), "undefinedundefinedundefined");
            assert_eq!(run(&mut third, &then), expected, "in the third engine ({mode:?}, {at})");
        }
    });
}

#[test]
fn values() {
    same(
        "var kept = [undefined, null, true, false, 0, -0, 1.5, -7, 1e300, NaN, Infinity, 2 ** 31, 12345678901234567890n, -(2n ** 200n)];
         let text = 'a\\u{1F600}\\uD800b'.repeat(20); const name = 'x'",
        "kept.map(v => Object.is(v, -0) ? '-0' : String(v)).join() + (text === 'a\\u{1F600}\\uD800b'.repeat(20)) + name",
        "undefined,null,true,false,0,-0,1.5,-7,1e+300,NaN,Infinity,2147483648,12345678901234567890,-1606938044258990275541962092341162602522202993782792835301376truex",
    );
}

#[test]
fn objects_and_their_order() {
    same(
        "const o = { b: 1, a: 2, 5: 'five', 1: 'one', get sum() { return this.a + this.b }, set sum(v) { this.a = v } };
         o.self = o; o.list = [o, [o]]; delete o.b; o.b = 10;
         Object.defineProperty(o, 'hidden', { value: 3, configurable: true });
         const frozen = Object.freeze([1, 2, { x: 1 }]), sealed = Object.seal({ y: 1 }), bare = Object.create(null, { z: { value: 1, enumerable: true } });
         const child = Object.create(o, { own: { value: 1, writable: true } });",
        "'use strict'; const out = [Object.keys(o).join(), o.sum, o.self === o, o.list[1][0] === o, o.hidden, Object.keys(o).includes('hidden')];
         o.sum = 5; out.push(o.a, child.a, Object.getPrototypeOf(child) === o, Object.isFrozen(frozen), Object.isSealed(sealed), Object.getPrototypeOf(bare), bare.z);
         try { frozen.push(1) } catch (e) { out.push(e.name) }
         try { sealed.q = 1 } catch (e) { out.push(e.name) }
         child.own = 7; out.push(child.own, o.own); out.join('|')",
        "1,5,a,sum,self,list,b|12|true|true|3|false|5|5|true|true|true||1|TypeError|TypeError|7|",
    );
}

#[test]
fn arrays() {
    same(
        "const holes = [1, , 3], far = []; far[5000] = 'far'; far[2] = 'near'; const more = [1, 2]; more.name = 'x';
         const mixed = [1, 'two', 3.5, null]; const long = Array.from({ length: 1000 }, (_, n) => n * 1.5);
         class Stack extends Array { top() { return this[this.length - 1] } } const stack = Stack.of(1, 2, 3); const none = []; none.length = 7;",
        "holes.push(4); mixed.push(5); stack.push(9);
         [holes.length, 1 in holes, holes.join(), far.length, Object.keys(far).join(), more.name, mixed.join(), long.length, long[999], stack.top(), stack.length,
          stack instanceof Stack, Array.isArray(stack), stack.map(x => x).constructor === Stack, none.length, 0 in none, long.indexOf(1.5)].join('|')",
        "4|false|1,,3,4|5001|2,5000|x|1,two,3.5,,5|1000|1498.5|9|4|true|true|true|7|false|1",
    );
}

#[test]
fn symbols() {
    same(
        "const own = Symbol('own'), bare = Symbol(), shared = Symbol.for('shared');
         const o = { [own]: 1, [shared]: 2, [Symbol.iterator]: function* () { yield 7 }, [bare]: 4, [Symbol.toStringTag]: 'Tagged' };",
        "[o[own], o[Symbol.for('shared')], [...o].join(), o[bare], String(o), own.description, bare.description, Symbol.keyFor(shared),
          Object.getOwnPropertySymbols(o).length, Symbol('own') === own, Object.getOwnPropertySymbols(o)[0] === own, Symbol.keyFor(own)].join('|')",
        "1|2|7|4|[object Tagged]|own||shared|5|false|true|",
    );
}

#[test]
fn functions_and_what_they_captured() {
    same(
        "function counter() { let n = 0; return { up: () => ++n, down() { return --n }, get n() { return n } } }
         const c = counter(), d = counter(); c.up(); c.up(); d.up();
         const fact = function self(n) { return n < 2 ? 1 : n * self(n - 1) };
         function rest(a, b = a + 1, ...more) { return [a, b, more.length, arguments.length].join() }
         const bound = rest.bind(null, 1, 2); const made = new Function('a', 'b', 'return a * b');
         const add = a => b => c => a + b + c; const add1 = add(1), add12 = add1(2);
         const loops = []; for (let i = 0; i < 3; i++) loops.push(() => i++);
         const me = { v: 5, arrow() { return () => this.v }, target() { return new.target } }; const arrow = me.arrow();
         rest.extra = { a: 1 }; function Old(v) { this.v = v } Old.prototype.get = function () { return this.v }; const old = new Old(3);
         loops[1]();",
        "[c.up(), c.down(), c.n, d.up(), fact(5), rest(1), rest(1, 2, 3, 4), bound(9), made(6, 7), add12(4), add1(1)(1), loops.map(f => f()).join(), arrow(),
          rest.extra.a, rest.name, rest.length, bound.name, fact.name, old.get(), old instanceof Old, new Old(8).get(), String(add)].join('|')",
        "3|2|2|2|120|1,2,0,1|1,2,2,4|1,2,1,3|42|7|3|0,2,2|5|1|rest|1|bound rest|self|3|true|8|a => b => c => a + b + c",
    );
}

#[test]
fn arguments_objects() {
    same(
        "function sloppy(a, b) { return [arguments, () => a, v => { a = v }] } const [mapped, get, set] = sloppy(1, 2, 3);
         function strict(a) { 'use strict'; return [arguments, v => { a = v }] } const [plain, change] = strict(1);",
        "mapped[0] = 5; const first = get(); set(6); change(9); [first, mapped[0], mapped.length, mapped[2], plain[0], Object.prototype.toString.call(mapped)].join()",
        "5,6,3,3,1,[object Arguments]",
    );
}

#[test]
fn scopes_that_code_looks_into() {
    same(
        "function make(code) { let secret = 10; var late = 1; return { run: s => eval(s), withIt: new Function('o', 'with (o) { return () => x + (typeof y) }')({ x: 3 }) } }
         const made = make(); made.run('secret += 5; var added = 2'); var plain = 1; delete globalThis.plain; globalThis.dynamic = 4;
         try { throw 42 } catch (e) { var caught = () => e }",
        "[made.run('secret + late'), made.withIt(), caught(), dynamic, typeof plain, delete globalThis.dynamic, typeof dynamic].join()",
        "16,3undefined,42,4,number,true,undefined",
    );
}

#[test]
fn globals() {
    same(
        "var v = 1; let l = 2; const c = 3; class K { static n = 4 } function f() { return v + l + c } globalThis.g = 5; undeclared = 6;",
        "l++; v++; let fails = ''; try { c = 1 } catch (e) { fails = e.name }
         [f(), K.n, g, undeclared, fails, 'l' in globalThis, 'v' in globalThis, delete globalThis.v, delete globalThis.undeclared, Object.keys(globalThis).join()].join('|')",
        "8|4|5|6|TypeError|false|true|false|true|v,f,g",
    );
}

#[test]
fn classes() {
    same(
        "const log = [];
         class Animal { #name; static #count = 0; static made() { return Animal.#count } kind = 'animal'; [`computed${1}`] = 1; at = Animal.made();
           constructor(name) { this.#name = name; Animal.#count++ } get name() { return this.#name } set name(v) { this.#name = v }
           #secret() { return 's' + this.#name } reveal() { return this.#secret() } static is(o) { return #name in o } speak() { return this.#name + ' speaks' } static { log.push('block') } }
         class Dog extends Animal { tricks = []; speak() { return super.speak() + ' woof' } static made() { return super.made() * 10 } teach = t => { this.tricks.push(t); return this } }
         class Err extends Error { constructor(m) { super(m); this.name = 'Err' } } class Table extends Map { get(k) { return super.get(k) ?? 'none' } }
         const rex = new Dog('Rex'); rex.teach('sit'); const err = new Err('bad'), table = new Table([[1, 2]]); const make = () => class { v = rex };",
        "const second = new Dog('Fido'); second.teach('roll').teach('beg'); rex.name = 'Max'; const other = new (make());
         [rex.speak(), rex.reveal(), rex.tricks.join(), second.speak(), second.tricks.join(), second.kind, second.computed1, second.at, Animal.made(), Dog.made(), Animal.is(rex), Animal.is({}),
          err instanceof Err, err instanceof Error, String(err), err.stack.includes('bad'), table.get(1), table.get(2), log.join(), other.v === rex, Dog.name, Object.getPrototypeOf(Dog) === Animal].join('|')",
        "Max speaks woof|sMax|sit|Fido speaks woof|roll,beg|animal|1|1|2|20|true|false|true|true|Err: bad|true|2|none|block|true|Dog|true",
    );
}

#[test]
fn collections() {
    same(
        "const key = { k: 1 }, m = new Map([['a', 1], [key, 2], [NaN, 3], [0, 4]]); m.delete('a'); m.set(m, 'self'); m.set('a', 5);
         const s = new Set([3, 1, 2]); s.delete(1); s.add(1); const walk = m.entries(); walk.next(); const left = s.values(); left.next();
         const weak = new WeakMap([[key, 'w']]), marks = new WeakSet([key]), ref = new WeakRef(key), registry = new FinalizationRegistry(() => {}); registry.register(key, 1, key);
         const array = [10, 20, 30].entries(); array.next(); const chars = 'xyz'[Symbol.iterator](); chars.next();",
        "[m.get(key), m.get(NaN), m.get(-0), m.get(m), [...m.keys()].map(k => typeof k).join(), m.size, [...s].join(), walk.next().value[1], [...left].join(), weak.get(key), marks.has(key),
          ref.deref() === key, registry.unregister(key), registry.unregister(key), [...array].join('/'), [...chars].join()].join('|')",
        "2|3|4|self|object,number,number,object,string|5|3,2,1|3|2,1|w|true|true|true|false|1,20/2,30|y,z",
    );
}

#[test]
fn buffers() {
    same(
        "const bytes = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]), words = new Uint16Array(bytes.buffer, 2, 2), view = new DataView(bytes.buffer, 4), floats = Float64Array.of(1.5, -2);
         const grows = new ArrayBuffer(4, { maxByteLength: 16 }), tracks = new Uint8Array(grows); const gone = new ArrayBuffer(8), before = new Uint8Array(gone); gone.transfer(); words.tag = 'w'; const big = new BigInt64Array([-5n]);",
        "bytes[2] = 9; grows.resize(8); view.setInt16(0, -2);
         [words[0], words.length, words.byteOffset, view.getUint8(1), bytes[5], floats.join(), tracks.length, grows.maxByteLength, before.length, gone.detached, words.tag, words.buffer === bytes.buffer, big[0], Object.keys(floats).join()].join('|')",
        "1033|2|2|254|254|1.5,-2|8|16|0|true|w|true|-5|0,1",
    );
}

#[test]
fn other_built_in_objects() {
    same(
        "const date = new Date(86400000), sticky = /(?<word>\\w+)\\s/gy; sticky.exec('one two '); const num = new Number(5), str = new String('text'), bool = new Boolean(false), sym = Object(Symbol.iterator), big = Object(5n);
         str.extra = 1; const target = { a: 1 }, seen = []; const proxy = new Proxy(target, { get(t, k) { seen.push(String(k)); return Reflect.get(t, k) } }); const { proxy: off, revoke } = Proxy.revocable({}, {}); revoke();
         const callable = new Proxy(function (a) { return a * 2 }, {}); const matches = 'a1b2c3'.matchAll(/[a-z](\\d)/g); matches.next();
         const error = new RangeError('far', { cause: 'reason' }); const many = new AggregateError([error], 'all'); const url = encodeURIComponent('a b');",
        "[date.toISOString(), sticky.lastIndex, sticky.exec('one two ').groups.word, sticky.source, num + 1, str.length, str[1], str.extra, bool.valueOf(), typeof sym, sym.valueOf() === Symbol.iterator, big + 1n, proxy.a, seen.join(),
          callable(4), typeof callable, [...matches].map(m => m[1]).join(), error.cause, many.errors[0] === error, Object.prototype.toString.call(error), url].join('|') + (() => { try { off.a } catch (e) { return e.name } })()",
        "1970-01-02T00:00:00.000Z|4|two|(?<word>\\w+)\\s|6|4|e|1|false|object|true|6|1|a|8|function|2,3|reason|true|[object Error]|a%20bTypeError",
    );
}

#[test]
fn iterator_helpers_in_the_middle() {
    same(
        "const it = [1, 2, 3, 4, 5, 6].values().filter(x => x % 2).map(x => x * 10); it.next(); const some = Iterator.from({ i: 0, next() { return { value: this.i++, done: this.i > 5 } } }).drop(1).take(3); some.next();
         const flat = [1, 2].values().flatMap(x => [x, x * 2]); flat.next();",
        "[[...it].join(), [...some].join(), [...flat].join()].join('|')",
        "30,50|2,3|2,2,4",
    );
}

#[test]
fn generators_in_the_middle() {
    same_compiled(
        "const log = [];
         function* inner() { try { const got = yield 'a'; log.push(got); yield 'b' } finally { log.push('closed') } return 'result' }
         function* outer(n) { for (const x of [1, 2, 3]) { yield x * n } const r = yield* inner(); yield r; for (let i = 0; i < 2; i++) { try { yield i } catch (e) { log.push(e) } } }
         const g = outer(10); g.next(); g.next(); const deep = outer(1); for (let i = 0; i < 4; i++) deep.next(); const fresh = outer(5), done = inner(); done.return(1);
         class Tree { constructor(l, v, r) { Object.assign(this, { l, v, r }) } *[Symbol.iterator]() { if (this.l) yield* this.l; yield this.v; if (this.r) yield* this.r } }
         const walk = new Tree(new Tree(null, 1, null), 2, new Tree(new Tree(null, 3, null), 4, null))[Symbol.iterator](); walk.next(); walk.next();",
        "[g.next().value, g.next().value, g.next('sent').value, g.next().value, g.next().value, g.throw('thrown').value, g.next().done, deep.next('x').value, deep.return('r').value, deep.next().done, fresh.next().value,
          done.next().done, [...walk].join(), log.join()].join('|')",
        "30|a|b|result|0|1|true|b|r|true|5|true|3,4|sent,closed,thrown,x,closed",
    );
}

#[test]
fn promises_and_async_functions_that_wait() {
    same_compiled(
        "const log = []; let open, fail; const gate = new Promise(r => { open = r }), bad = new Promise((_, r) => { fail = r });
         async function work(name) { log.push(name); try { const v = await gate; log.push(name + v); for await (const x of feed()) log.push(name + x); await bad } catch (e) { log.push('caught ' + e) } finally { log.push('end') } return name + '!' }
         async function* feed() { yield 1; await null; yield 2 }
         const both = Promise.all([work('w'), gate.then(v => v * 2)]).then(all => { log.push(all.join()) }); const arrow = (async () => { await gate; return this === globalThis })();
         Promise.race([gate, new Promise(() => {})]).then(v => log.push('race' + v)); Promise.any([bad, gate]).then(v => log.push('any' + v)); Promise.allSettled([bad, gate]).then(a => log.push(a.map(x => x.status).join('+')));
         const agen = feed(); agen.next().then(r => log.push('feed' + r.value)); const settled = Promise.resolve(4), { promise, resolve } = Promise.withResolvers();",
        "open(5); globalThis.finish = () => fail('no'); log.join()",
        "w,feed1",
    );
    same_compiled(
        "const log = []; let open; const gate = new Promise(r => { open = r }); async function work(n) { const v = await gate; await null; log.push(n + v); if (n > 1) return work(n - 1); return 'done' }
         const p = work(3); p.then(v => log.push(v)); async function* gen() { try { const a = yield 1; log.push('got' + a); await gate; yield 2 } finally { log.push('fin') } } const it = gen(); it.next(); const q = it.next('x'), last = it.return('r');
         q.then(r => log.push('q' + r.value)); last.then(r => log.push('last' + r.value + r.done))",
        "open('v'); globalThis.shown = () => log.join(); 0",
        "0",
    );
}

/// What comes after the jobs ran.
#[track_caller]
fn same_later(first: &str, then: &str, shown: &str, expected: &str) {
    let at = std::panic::Location::caller();
    let (first, then, shown, expected) = (first.to_owned(), then.to_owned(), shown.to_owned(), expected.to_owned());
    on_big_stack(move || {
        for mode in &MODES[..MODES.len() - 1] {
            let mut engine = made(mode);
            // Without the jobs that this makes: those are in the state.
            assert!(engine.eval_value(&first).unwrap().is_ok(), "{at}");
            let state = engine.save_state(&[]).unwrap_or_else(|e| panic!("{e} ({mode:?}, {at})"));
            run(&mut engine, &then);
            assert_eq!(run(&mut engine, &shown), expected, "where it ran first ({mode:?}, {at})");
            let mut second = made(mode);
            second.restore_state(&state).unwrap_or_else(|e| panic!("{e} ({mode:?}, {at})"));
            run(&mut second, &then);
            assert_eq!(run(&mut second, &shown), expected, "in the second engine ({mode:?}, {at})");
        }
    });
}

#[test]
fn jobs_that_wait() {
    same_later(
        "const log = []; Promise.resolve(1).then(v => log.push('then' + v)).finally(() => log.push('finally'));
         (async () => { log.push('start'); await null; log.push('one'); await { then(r) { log.push('thenable'); r() } }; log.push('two') })();
         const agen = (async function* () { try { yield 1; yield 2 } finally { log.push('fin') } })(); agen.next().then(r => log.push('a' + r.value)); agen.next().then(r => log.push('a' + r.value)); agen.return(3).then(r => log.push('a' + r.value + r.done));
         Promise.all([1, Promise.resolve(2)]).then(v => log.push('all' + v))",
        "log.push('more')",
        "log.join()",
        "start,more,then1,one,finally,thenable,a1,all1,2,two,a2,fin,a3true",
    );
}

#[test]
fn async_functions_go_on() {
    same_later(
        "const log = []; let open, fail; const gate = new Promise(r => { open = r }), bad = new Promise((_, r) => { fail = r });
         async function* feed() { yield 1; await null; yield 2 }
         async function work(n) { try { const v = await gate; log.push(n + v); for await (const x of feed()) log.push(n + x); await bad } catch (e) { log.push('caught ' + e) } finally { log.push('end') } return n + '!' }
         Promise.all([work('w'), gate.then(v => v + 1)]).then(all => { log.push(all.join('+')) });
         Promise.race([gate, new Promise(() => {})]).then(v => log.push('race' + v)); Promise.allSettled([bad, gate]).then(a => log.push(a.map(x => x.status).join('+')));",
        "open('v'); fail('no')",
        "log.sort().join()",
        "caught no,end,racev,rejected+fulfilled,w!+v1,w1,w2,wv",
    );
}

#[test]
fn changes_to_built_ins() {
    same(
        "Array.prototype.sum = function () { return this.reduce((a, b) => a + b, 0) }; delete Array.prototype.at; const push = Array.prototype.push; Array.prototype.push = function (...v) { return push.apply(this, v.map(x => x * 2)) };
         Object.freeze(Math); Object.prototype.shared = 'all'; const kept = JSON.parse; JSON.parse = null; Map.prototype.gone = Set; delete globalThis.Set; String.prototype[Symbol.for('len')] = function () { return this.length };
         Object.defineProperty(Function.prototype, 'twice', { get() { return (...a) => this(...a) * 2 } }); globalThis.parseFloat = x => 'mine'; Number.prototype.toString.note = 'n'",
        "const a = [1, 2]; a.push(3); let frozen = ''; try { (() => { 'use strict'; Math.x = 1 })() } catch (e) { frozen = e.name }
         [a.sum(), typeof a.at, frozen, ({}).shared, kept('[1]')[0], JSON.parse, typeof Set, new Map().gone.name, 'abc'[Symbol.for('len')](), (x => x + 1).twice(2), parseFloat('1'), (5).toString.note, Object.keys(Array.prototype).join()].join('|')",
        "9|undefined|TypeError|all|1||undefined|Set|3|6|mine|n|sum",
    );
}

#[test]
fn literals_and_templates() {
    same_compiled(
        "const tag = (s, ...v) => [s, ...v]; const site = x => tag`a${x}b`; const first = site(1)[0]; const re = () => /x/g; const big = () => ({ a: [1, { b: 2 }], c: 'text', d: [1.5, 2.5, 3.5] });",
        "[site(2)[0] === first, first.raw.join(), re() !== re(), JSON.stringify(big()), big().a !== big().a].join('|')",
        "true|a,b|true|{\"a\":[1,{\"b\":2}],\"c\":\"text\",\"d\":[1.5,2.5,3.5]}|true",
    );
}

#[cfg(feature = "intl")]
#[test]
fn dates_and_formats() {
    same(
        "const day = Temporal.PlainDate.from('2026-02-28'), zoned = Temporal.ZonedDateTime.from('2026-03-01T10:00:00+01:00[Europe/Amsterdam]'), lasts = Temporal.Duration.from('P1DT2H'), at = Temporal.Instant.from('2026-01-01T00:00:00Z'), time = Temporal.PlainTime.from('12:30');
         const amount = new Intl.NumberFormat('en-US', { minimumFractionDigits: 2 }), format = amount.format, sorts = new Intl.Collator('de').compare;",
        "[day.add({ days: 1 }), zoned.add({ hours: 1 }), lasts, at, time.add({ minutes: 45 }), format(1234.5), amount.resolvedOptions().locale, sorts('a', 'b')].join('|')",
        "2026-03-01|2026-03-01T11:00:00+01:00[Europe/Amsterdam]|P1DT2H|2026-01-01T00:00:00Z|13:15:00|1,234.50|en-US|-1",
    );
}

/// Loads `count`, `all` and `later`, which `main` imports, each in its own way.
fn load(spec: &str, _: &str) -> Option<(String, String)> {
    let source = match spec.trim_start_matches("./") {
        "count" => "export let n = 0; export function up() { return ++n } export default class Counter { static of = import.meta.url } export const box = { n: 1 };",
        "all" => "export * from './count'; export * as inner from './count'; export { default as Counter, n as total } from './count'; globalThis.runs = (globalThis.runs ?? 0) + 1;",
        "later" => "import { up } from './count'; export const x = up() * 100; await null; export const y = x + 1;",
        _ => return None,
    };
    Some((spec.trim_start_matches("./").to_owned(), source.to_owned()))
}

#[test]
fn modules() {
    on_big_stack(|| {
        for mode in MODES {
            let mut first = made(mode);
            let main = "import * as all from './all'; import Counter, { n, up } from './count'; up();
                globalThis.now = () => [n, all.n, all.total, all.inner.n, all.inner === all, Counter === all.Counter, Object.keys(all).join('+'), Counter.of, import.meta.url].join();
                globalThis.up = up; globalThis.more = async () => { const l = await import('./later'); const a = await import('./all'); globalThis.seen = [l.x, l.y, a === all, runs].join() }; export const here = 1;";
            assert!(matches!(first.eval_module(main, "main", load), Ok(Completion::Value(_))), "{mode:?}");
            let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e} ({mode:?})"));
            let mut second = made(mode);
            assert!(matches!(second.eval_module("import './count'; export let gone = 1", "gone", load), Ok(Completion::Value(_))));
            second.restore_state(&state).unwrap_or_else(|e| panic!("{e} ({mode:?})"));
            second.set_module_loader(load);
            for engine in [&mut first, &mut second] {
                assert_eq!(run(engine, "up(); now()"), "2,2,2,2,false,true,Counter+box+inner+n+total+up,count,main", "{mode:?}");
                run(engine, "more()");
                assert_eq!(run(engine, "seen + now().slice(0, 5)"), "300,301,true,13,3,3", "{mode:?}");
            }
            // One that runs now is there already.
            let next = second.eval_module("import { here } from 'main'; import { n } from './count'; globalThis.last = here + n", "next", |spec, from| {
                if spec == "main" { Some(("main".into(), "throw 1".into())) } else { load(spec, from) }
            });
            assert!(matches!(next, Ok(Completion::Value(_))), "{mode:?}");
            assert_eq!(run(&mut second, "last"), "4", "{mode:?}");
        }
    });
}

#[test]
fn a_module_that_waits_is_refused() {
    on_big_stack(|| {
        let mut engine = Engine::new();
        let _ = engine.eval_module("await new Promise(() => {}); export const a = 1", "main", load);
        assert_eq!(engine.save_state(&[]).err().unwrap().0, "a module has not run to its end");
    });
}

#[test]
fn a_long_chain_needs_no_stack() {
    same("let head = null; for (let i = 0; i < 200000; i++) head = { next: head, i }; let f = () => 0; for (let i = 0; i < 50000; i++) { const g = f; f = () => g }", "let n = 0; for (let at = head; at; at = at.next) n += at.i; n", "19999900000");
}

#[lumen_bind::module(name = "game")]
pub mod game {
    use super::*;
    use std::cell::Cell;

    /// Items that belong to somebody.
    #[class]
    pub struct Chest {
        pub items: Vec<String>,
    }

    #[methods]
    impl Chest {
        #[constructor]
        pub fn new(items: Vec<String>) -> Self {
            Chest { items }
        }

        pub fn put(&mut self, item: String) -> usize {
            self.items.push(item);
            self.items.len()
        }

        #[getter]
        pub fn all(&self) -> String {
            self.items.join("+")
        }
    }

    /// Something open that no state can have.
    #[class]
    pub struct Socket {
        pub id: Cell<u32>,
    }

    #[methods]
    impl Socket {
        #[constructor]
        pub fn new(id: u32) -> Self {
            Socket { id: Cell::new(id) }
        }

        #[getter]
        pub fn id(&self) -> u32 {
            self.id.get()
        }
    }

    #[op]
    pub fn double(x: f64) -> f64 {
        x * 2.0
    }
}

impl Stored for game::Chest {
    const NAME: &'static str = "game.Chest";

    fn store(&self) -> NativeResult<Data> {
        Ok(Data::List(self.items.iter().map(|item| Data::Str(item.clone())).collect()))
    }

    fn restore(data: Data) -> NativeResult<Self> {
        let Data::List(items) = data else { return Err(NativeError::value_error("no items")) };
        let text = |item| if let Data::Str(text) = item { Ok(text) } else { Err(NativeError::value_error("no item")) };
        Ok(game::Chest { items: items.into_iter().map(text).collect::<Result<_, _>>()? })
    }
}

fn greet(ctx: &mut Ctx, _: Value, args: &[Value]) -> Result<Value, Value> {
    let name = args.first().cloned().unwrap_or_default();
    let Value::Str(name) = name else { return Err(ctx.make_error("TypeError", "no name")) };
    Ok(Value::str(&format!("hello {}", &*name)))
}

/// An engine with functions, classes and a closure of the host.
fn host_engine(base: f64) -> Engine {
    register_stored::<game::Chest>().unwrap();
    let mut engine = Engine::new();
    engine.define_global("greet", 1, greet);
    engine.define_module::<game::Module>().unwrap_or_else(|_| panic!("a module"));
    let add = engine.ctx().new_native_fn("add", 1, std::rc::Rc::new(move |_: &mut Ctx, _: Value, args: &[Value]| match args {
        [Value::Num(n)] => Ok(Value::Num(n + base)),
        _ => Ok(Value::Undefined),
    }));
    let global = engine.global_object();
    engine.ctx().set_member(&global, "add", add).unwrap_or_else(|_| panic!("a global"));
    engine.name_host_objects().unwrap();
    engine
}

#[test]
fn functions_and_classes_of_the_host() {
    on_big_stack(|| {
        let mut first = host_engine(100.0);
        run(
            &mut first,
            "const chest = new game.Chest(['sword']); chest.put('bow'); chest.label = 'mine'; const list = [greet, add, game.double, chest]; greet.note = 1; game.own = () => chest.all;
             class Big extends game.Chest { get count() { return this.all.split('+').length } } const big = new Big(['a', 'b'])",
        );
        let state = first.save_state(&[]).unwrap();
        let mut second = host_engine(1000.0);
        second.restore_state(&state).unwrap();
        let shown = run(
            &mut second,
            "chest.put('shield'); [list[0]('you'), list[1](1), list[2](4), list[3].all, chest.label, greet.note, greet === list[0], game.own(), chest instanceof game.Chest, new game.Chest(['x']).all, big.count, big.put('c'), big.count].join('|')",
        );
        assert_eq!(shown, "hello you|1001|8|sword+bow+shield|mine|1|true|sword+bow+shield|true|x|2|3|3");
    });
}

#[test]
fn what_cannot_be_saved_is_named() {
    on_big_stack(|| {
        let refused = |source: &str| {
            let mut engine = host_engine(1.0);
            run(&mut engine, source);
            engine.save_state(&[]).err().unwrap_or_else(|| panic!("{source} is saved")).0
        };
        let why = refused("const world = { players: [{ link: new game.Socket(5) }] }");
        assert_eq!(why, "cannot save world.players[0].link: it is an object of the host, which needs `register_stored`, `Engine::name_host_objects` or `Engine::set_permanent`");
        let starts = |source: &str, start: &str| {
            let why = refused(source);
            assert!(why.starts_with(start), "{why}");
        };
        starts("function f() { let s = new game.Socket(5); return () => s } var g = f()", "cannot save a variable of g:");
        starts("Array.prototype.link = [new game.Socket(1)]", "cannot save Array.prototype.link[0]:");
        starts("var m = new Map([[1, new game.Socket(1)]])", "cannot save an object in m:");
        starts("var shared = new SharedArrayBuffer(8)", "cannot save shared: it is memory that others can share");

        let mut engine = host_engine(1.0);
        run(&mut engine, "const socket = new game.Socket(5)");
        let socket = engine.eval_value("socket").unwrap().unwrap_or_else(|_| panic!("a socket"));
        engine.set_permanent("socket", &socket);
        let state = engine.save_state(&[]).unwrap();
        let mut second = host_engine(1.0);
        let why = second.restore_state(&state).err().unwrap().0;
        assert_eq!(why, "the state needs the permanent value 'socket', which this runtime does not have");
        let own = second.eval_value("new game.Socket(77)").unwrap().unwrap_or_else(|_| panic!("a socket"));
        second.set_permanent("socket", &own);
        second.restore_state(&state).unwrap();
        assert_eq!(run(&mut second, "socket.id"), "77");

        let state = host_engine(1.0).save_state(&[]).unwrap();
        let mut bare = Engine::new();
        let why = bare.restore_state(&state).err().unwrap().0;
        assert!(why.contains("of the host, which this engine does not have"), "{why}");
    });
}

#[test]
fn held_values() {
    on_big_stack(|| {
        let mut engine = Engine::new();
        run(&mut engine, "let n = 1; globalThis.f = () => ++n");
        let f = engine.eval_value("f").unwrap().unwrap_or_else(|_| panic!("a function"));
        let state = engine.save_state(&[f, Value::Num(4.0)]).unwrap();
        let mut second = Engine::new();
        let held = second.restore_state(&state).unwrap();
        assert!(matches!(held[1], Value::Num(4.0)));
        let called = second.call_function(&held[0], Value::Undefined, &[]);
        assert!(matches!(called, Ok(Value::Num(2.0))));
        assert_eq!(run(&mut second, "n"), "2");
    });
}

#[test]
fn a_load_that_fails_changes_nothing() {
    on_big_stack(|| {
        let mut engine = Engine::new();
        run(&mut engine, "const s = Symbol.for('new one'); let a = [s, { b: 1 }]; Array.prototype.x = 1");
        let state = engine.save_state(&[]).unwrap();
        let mut second = Engine::new();
        run(&mut second, "let mine = { v: 1 }; Array.prototype.y = 2");
        for cut in [1, 9, 40, state.len() / 2, state.len() - 1] {
            assert!(second.restore_state(&state[..cut]).is_err());
        }
        assert!(second.restore_state(b"").is_err());
        assert_eq!(run(&mut second, "mine.v + [].y + typeof [].x"), "3undefined");
    });
}

#[test]
fn a_script_that_runs_cannot_be_saved() {
    fn save(ctx: &mut Ctx, _: Value, _: &[Value]) -> Result<Value, Value> {
        let engine = ctx.op_state().get::<*mut Engine>().copied().unwrap();
        // SAFETY: only for this test, which has the engine for as long as the script runs.
        let saved = unsafe { &mut *engine }.save_state(&[]);
        Ok(Value::str(&saved.err().map_or_else(|| "saved".to_owned(), |e| e.0)))
    }
    on_big_stack(|| {
        let mut engine = Engine::new();
        engine.define_global("save", 0, save);
        let at: *mut Engine = &mut engine;
        engine.ctx().op_state().put(at);
        assert_eq!(run(&mut engine, "save()"), "a script is running");
        assert_eq!(run(&mut engine, "(() => save())()"), "a script is running");
    });
}

/// The hash of a text is another one in each process, and so are all addresses.
#[test]
fn another_process() {
    const FILE: &str = "LUMEN_SAVED_JS_STATE";
    if let Ok(path) = std::env::var(FILE) {
        return on_big_stack(move || {
            let mut engine = host_engine(5.0);
            engine.restore_state(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(run(&mut engine, "resume('x'); [...left].join() + chest.all + add(1) + many.get('k77') + Object.keys(o).join()"), "2,3sword677b,a");
            assert_eq!(run(&mut engine, "log.join()"), "wait,x");
        });
    }
    on_big_stack(|| {
        let mut engine = host_engine(1.0);
        run(
            &mut engine,
            "const left = (function* () { yield 1; yield 2; yield 3 })(); left.next(); const chest = new game.Chest(['sword']); const many = new Map(); for (let i = 0; i < 100; i++) many.set('k' + i, i); const o = { b: 1, a: 2 };
             const log = ['wait']; let resume; (async () => log.push(await new Promise(r => { resume = r })))()",
        );
        let path = std::env::temp_dir().join(format!("lumen-js-state-{}", std::process::id()));
        lumen_os::fs::replace_file(&path, &engine.save_state(&[]).unwrap(), false).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "another_process"]).env(FILE, &path).output();
        std::fs::remove_file(&path).unwrap();
        let output = output.unwrap();
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    });
}

#[test]
fn natives_that_wait_for_promises() {
    same_later(
        "const log = []; const later = [];
         const wait = v => new Promise(r => later.push(() => r(v)));
         Array.fromAsync([wait(1), wait(2), 3], async v => v * 2).then(a => log.push('mapped ' + a));
         Array.fromAsync({ length: 2, 0: wait('a'), 1: 'b' }).then(a => log.push('listed ' + a));
         const five = wait(5);
         Array.fromAsync((async function* () { yield 1; yield await five })()).then(a => log.push('asked ' + a));
         Array.fromAsync([wait(1)], () => { throw 'bad' }).catch(e => log.push('failed ' + e));
         const closing = { [Symbol.iterator]() { return this }, next: () => ({ done: false, value: Promise.reject('no') }), return() { log.push('closed'); return {} } };
         (async () => { try { for await (const v of closing); } catch (e) { log.push('caught ' + e) } })()",
        "later.forEach(f => f())",
        "log.join()",
        "closed,caught no,failed bad,listed a,b,asked 1,5,mapped 2,4,6",
    );
}

/// An element far from the others of its array is as small in an engine that loaded it.
#[test]
fn arrays_with_holes_stay_small() {
    on_big_stack(|| {
        let mut engine = Engine::new();
        run(&mut engine, "const far = [1, 2]; far[900000] = 3; const held = new Array(500000); held[400000] = 4");
        let state = engine.save_state(&[]).unwrap();
        let mut second = Engine::new();
        second.restore_state(&state).unwrap();
        assert_eq!(run(&mut second, "[far.length, far[900000], 5 in far, held.length, held[400000], Object.keys(held)].join()"), "900001,3,false,500000,4,400000");
        assert!(second.save_state(&[]).unwrap().len() < state.len() + 100);
    });
}

#[test]
fn elements_beside_packed_ones() {
    same(
        "const a = []; a[300] = 1; a[200] = 2; a[400] = 3; const b = [1, , 3]; b[7] = 'x'; b[1] = 'y'; delete b[0]; const c = [, , 1]; c[0] = 'z'",
        "[Object.keys(a), a[200], a.length, Object.keys(b), b[1], b[7], b.length, Object.keys(c), c[0]].join('|')",
        "200,300,400|2|401|1,2,7|y|x|8|0,2|z",
    );
}

#[test]
fn fields_with_symbols() {
    same(
        "const first = Symbol('first'), second = Symbol('second');
         const make = eval(`(class { [first] = 1; [second] = this[first] + 1; named = 'n'; ['com' + 'puted'] = 4; code() { return eval('this[second]') } })`);",
        "for (let k = 0; k < 9; k++) Symbol('more');
         const o = new make(); const [a, b] = Object.getOwnPropertySymbols(o); [o[first], o[second], o.code(), a === first, b === second, Object.keys(o)].join()",
        "1,2,2,true,true,named,computed",
    );
}

#[test]
fn functions_in_fields_know_their_lines() {
    let first = "const make = eval(`(class { constructor() { this.own = 1 }\n\n fail = () => { throw new Error('x') } })`), plain = eval(`(class {\n\n\n fail = () => { throw new Error('x') } })`);
         const line = made => { try { new made().fail() } catch (error) { return error.stack.split('\\n')[1].replace(/^.*?:(\\d+:\\d+)\\)?$/, '$1') } };
         const before = [line(make), line(plain)].join()";
    same(first, "[[line(make), line(plain)].join() === before, before].join()", "true,3:23,4:23");
}

/// What a registry has yet to tell of when a state is made is told by the engine that goes on with it.
#[test]
fn a_registry_tells_of_what_was_collected_for_a_state() {
    same_later(
        "var told = []; const registry = new FinalizationRegistry(held => told.push(held)); let kept = {}; registry.register(kept, 'kept');
         (() => { let ring = {}; ring.ring = ring; registry.register(ring, 'gone') })()",
        "0",
        "told.join()",
        "gone",
    );
}

#[test]
fn modules_with_an_import_map_resolve_as_before() {
    on_big_stack(|| {
        for mode in MODES {
            let engine = || {
                let mut engine = made(mode);
                engine.ctx().ensure_import_map_for_host();
                engine
            };
            let mut first = engine();
            let main = "globalThis.resolve = import.meta.resolve; globalThis.where = import.meta.url";
            assert!(matches!(first.eval_module(main, "https://a.example/in/main.js", load), Ok(Completion::Value(_))), "{mode:?}");
            let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e} ({mode:?})"));
            let mut second = engine();
            second.restore_state(&state).unwrap_or_else(|e| panic!("{e} ({mode:?})"));
            let ask = "let e; try { resolve('bare') } catch (error) { e = error.name } [resolve('./x.js'), resolve('../y.js'), where, resolve.name, resolve.length, e].join()";
            let told = run(&mut first, ask);
            assert_eq!(told, "https://a.example/in/x.js,https://a.example/y.js,https://a.example/in/main.js,resolve,1,TypeError");
            assert_eq!(run(&mut second, ask), told, "{mode:?}");
        }
    });
}
