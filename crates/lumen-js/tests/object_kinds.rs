//! Properties of errors, dates, wrappers, texts, arrays and argument lists, which sites remember as those of any object.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn field_stores_keep_references_on_hits_misses_and_live_uses() {
    check(
        r#"
        function put(o, v) { "use strict"; o.link = v; }
        function pair(o, v) { o.link = v; o.second = v; return v; }
        function attach(a) {
            for (const x of a) if (x.prev) x.prev.link = x;
        }
        const head = {link: null}, a = [head];
        for (let k = 1; k <= 64; k++) a.push({k, prev: a[k - 1], link: null});
        for (let j = 0; j < 300; j++) {
            attach(a);
            put(head, {k: j});
            put(head, a[1]);
            pair(a[2], a[3]);
        }
        const end = a.pop(), third = a[3];
        a.length = 0;
        const out = [head.link.k, head.link.link.second === third, end.prev.link === end];
        const other = {}, sym = Symbol("id");
        put(other, sym);
        out.push(other.link === sym);
        put(other, 123n);
        out.push(other.link === 123n);
        put(other, "old");
        out.push(pair(other, end) === end, other.link === other.second);
        let captured, calls = 0;
        const setter = {set link(v) { captured = v; calls++; }};
        put(setter, {ref: third});
        out.push(captured.ref === third, calls);
        try { put(Object.freeze(other), head); } catch (e) { out.push(e.name); }
        out.push(other.link === end, end.prev.k);
        out.join("|")
        "#,
        "1|true|true|true|true|true|true|true|1|TypeError|true|63",
    );
}

/// Own ones, inherited ones and missing ones, at a site for each kind and at one for all.
#[test]
fn fields_of_every_kind_of_object() {
    check(
        "class E extends Error { constructor(m) { super(m); this.code = 7; } get twice() { return this.code * 2; } }
         class W extends Number { get twice() { return this * 2; } }
         const list = [1, 2]; list.extra = 'x'; list.length = 5;
         const args = (function () { return arguments; })(1, 2, 3); args.extra = 'a';
         const text = new String('abc'); text.extra = 't';
         const date = new Date(3); date.extra = 'd';
         const view = new Uint8Array(3); view.extra = 'v';
         const map = new Map([[1, 2]]); map.extra = 'm';
         const f = function (a, b) {}; f.extra = 'f';
         const all = [new Error('one'), new E('two'), new TypeError('three', { cause: 4 }), date, args, new W(21), new Boolean(true), text, list, /x/g, map, view, f, { message: 'own', length: 1, extra: 'o' }, Object.create(list), Object.create(text)];
         function at_all(o) { return [o.message, o.name === undefined ? '-' : o.name, o.length, o.extra, o.code, o.twice, o.cause, o.missing].map(v => v === undefined ? '-' : v).join('/'); }
         let out; for (let i = 0; i < 300; i++) out = all.map(at_all);
         function err(o) { return o.message + o.code; } function len(o) { return o.length; } function strLen(o) { return o.length + o[1]; } function arr(o) { return o.extra + o.length; }
         const one = [];
         { let r; for (let i = 0; i < 1500; i++) r = err(all[1]); one.push(r); }
         { let r; for (let i = 0; i < 1500; i++) r = len(args) + len(args); one.push(r); }
         { let r; for (let i = 0; i < 1500; i++) r = strLen(text); one.push(r); }
         { let r; for (let i = 0; i < 1500; i++) r = arr(list); one.push(r); }
         { let r; for (let i = 0; i < 1500; i++) r = len(all[i % all.length]); one.push(r); }
         out.join(' ') + ' ' + one.join(' ')",
        "one/Error/-/-/-/-/-/- two/Error/-/-/7/14/-/- three/TypeError/-/-/-/-/4/- -/-/-/d/-/-/-/- -/-/3/a/-/-/-/- -/-/-/-/-/42/-/- -/-/-/-/-/-/-/- -/-/3/t/-/-/-/- -/-/5/x/-/-/-/- -/-/-/-/-/-/-/- -/-/-/m/-/-/-/- -/-/3/v/-/-/-/- -/f/2/f/-/-/-/- own/-/1/o/-/-/-/- -/-/5/x/-/-/-/- -/-/3/t/-/-/-/- two7 6 3b x5 3",
    );
}

/// Over what is there, as new ones, where a setter or a constant is in the way, and frozen.
#[test]
fn fields_written_to_every_kind_of_object() {
    check(
        "const kinds = [() => new Error('m'), () => new Date(1), () => (function () { return arguments; })(1), () => new Number(1), () => new String('ab'), () => [1, 2], () => /r/, () => new Map(), () => function () {}, () => ({}), () => new Uint8Array(2)];
         function put(o, v) { o.first = v; o.message = v; o.first += v; o.count = (o.count || 0) + 1; o.count++; return o; }
         function strict(o, v) { 'use strict'; try { o.first = v; return 'set'; } catch (e) { return e.constructor.name; } }
         let out;
         for (let i = 0; i < 300; i++) {
             out = kinds.map(k => { const o = put(k(), 3); return [o.first, o.message, o.count, Object.keys(o).join('-')].join('/'); });
             out.push(...kinds.map(k => { let o = k(); if (!(o instanceof Uint8Array)) o = Object.freeze(o); return strict(o, 1) + (o.first === 1); }));
             out.push(...kinds.map(k => { const o = Object.defineProperty(k(), 'first', { get() { return 'got'; }, configurable: true }); return strict(o, 1) + o.first; }));
         }
         out.join(' ')",
        "6/3/2/first-count 6/3/2/first-message-count 6/3/2/0-first-message-count 6/3/2/first-message-count 6/3/2/0-1-first-message-count 6/3/2/0-1-first-message-count 6/3/2/first-message-count 6/3/2/first-message-count 6/3/2/first-message-count 6/3/2/first-message-count 6/3/2/0-1-first-message-count TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse TypeErrorfalse settrue TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot TypeErrorgot",
    );
}

#[test]
fn literals_keep_live_inputs_and_own_their_temporaries() {
    check(
        r#"
        function make(shared, i) {
            const node = {shared, label: "node" + i, child: {i}, again: shared};
            const row = [shared, node, {node}, shared, [node.child, , shared]];
            return {row, shared, node, id: shared.id};
        }
        const keep = [];
        for (let i = 0; i < 500; ++i) keep.push(make({id: -i}, i));
        const a = keep[11], b = keep.pop();
        keep.length = 0;
        const r = a.row;
        r[4][0].i += 3;
        r[0].id = 50;
        [r[1] === a.node, r[2].node === a.node, r[0] === r[3],
         a.shared === a.node.again, r[4][2].id, a.id, a.node.child.i, 1 in r[4],
         a.node.label, b.node.label, b.node.shared.id, Object.keys(a.node).join()].join("|")
        "#,
        "true|true|true|true|50|-11|14|false|node11|node499|-499|shared,label,child,again",
    );
}

/// Of objects whose shape a site knows: deleted, turned into accessors, made read-only.
#[test]
fn fields_that_come_and_go() {
    check(
        "function read(o) { return o.message + '|' + o.extra; }
         const make = [() => new Error('m'), () => new Date(1), () => (function () { return arguments; })(1), () => new Boolean(1), () => new String('ab'), () => [1, 2]];
         const out = [];
         for (const k of make) {
             const o = k(); o.message = 'm'; o.extra = 1;
             const hot = () => { let r; for (let i = 0; i < 500; i++) r = read(o); return r; };
             out.push(hot()); delete o.extra; out.push(hot());
             Object.getPrototypeOf(o).extra = 'up'; out.push(hot()); delete Object.getPrototypeOf(o).extra; out.push(hot());
             Object.defineProperty(o, 'message', { get() { return 'acc'; }, configurable: true }); out.push(hot());
             Object.defineProperty(o, 'message', { value: 'fixed', writable: false }); out.push(hot());
             o.message = 'no'; out.push(hot()); Object.setPrototypeOf(o, { extra: 'other' }); out.push(hot());
         }
         out.join()",
        "m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other,m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other,m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other,m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other,m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other,m|1,m|undefined,m|up,m|undefined,acc|undefined,fixed|undefined,fixed|undefined,fixed|other",
    );
}

/// Of arrays, of what only looks like one, of texts and functions, at one site and at many.
#[test]
fn lengths() {
    check(
        "function len(o) { return o.length; }
         function loop(o) { let s = 0; for (let i = 0; i < o.length; i++) s += o[i]; return s; }
         const like = { length: 3, 0: 1, 1: 2, 2: 3 };
         class L extends Array {} const own = new L(); own.push(1, 2);
         const frozen = Object.freeze([1, 2, 3, 4]); const getter = { get length() { return 9; } };
         const all = [[], [1, 2, 3], like, own, frozen, getter, 'text', new String('texts'), function (a, b, c) {}, { length: 'word' }, new Float64Array(6), [1, , 3], {}, 5];
         let out; for (let i = 0; i < 400; i++) out = all.map(len);
         const loops = []; for (const o of [[1, 2, 3], like, own, new Float64Array([1, 2]), (function () { return arguments; })(4, 5)]) { let r; for (let i = 0; i < 400; i++) r = loop(o); loops.push(r); }
         const grow = []; let seen = 0; for (let i = 0; i < 3000; i++) { grow.push(i); seen += len(grow); if (i % 7 === 0) grow.length = grow.length - 1; if (i % 100 === 99) grow.length += 2; }
         const text = new String('abc'); text.length = 9; delete text.length; const sub = new (class extends String { get size() { return this.length; } })('four');
         for (let i = 0; i < 400; i++) sub.size;
         out.join() + ' ' + loops + ' ' + seen + ' ' + grow.length + ' ' + text.length + ' ' + sub.size + ' ' + Object.getOwnPropertyNames(sub)",
        "0,3,3,2,4,9,4,5,3,word,6,3,, 6,6,3,3,9 3944571 2631 3 4 0,1,2,3,length",
    );
}

/// Their characters and length are properties that stay as they are.
#[test]
fn texts_as_objects() {
    check(
        r#"const t = new String('h\u00e9y'); t.extra = 1; t[5] = 'five';
         function strict(f) { 'use strict'; try { return f(); } catch (e) { return e.constructor.name; } }
         const at = (o, i) => o[i];
         let r; for (let i = 0; i < 1000; i++) r = at(t, i % 6);
         [
             Object.getOwnPropertyNames(t).join(), Object.keys(t).join(), at(t, 1), at(t, 3), at(t, 5), t.length, '1' in t, '3' in t, t.hasOwnProperty(2), t.hasOwnProperty('length'),
             strict(function () { 'use strict'; t[0] = 'x'; }), strict(function () { 'use strict'; delete t[1]; }), strict(function () { 'use strict'; t.length = 1; }), delete t[5], delete t[7], t + '!',
             JSON.stringify(Object.getOwnPropertyDescriptor(t, 1)), JSON.stringify(Object.getOwnPropertyDescriptor(t, 'length')), JSON.stringify(t), JSON.stringify({ t }), [...t].join('.'), Object.entries(t).join(';'),
             Object.assign({}, t)[1], { ...t }.extra, (() => { let k = ''; for (const n in t) k += n + ' '; return k; })(), Object.isFrozen(Object.freeze(new String('a'))), new String('').length, Object('xy').length,
         ].join('|')"#,
        "0,1,2,5,length,extra|0,1,2,5,extra|é||five|3|true|false|true|true|TypeError|TypeError|TypeError|true|true|héy!|{\"value\":\"é\",\"writable\":false,\"enumerable\":true,\"configurable\":false}|{\"value\":3,\"writable\":false,\"enumerable\":false,\"configurable\":false}|\"héy\"|{\"t\":\"héy\"}|h.é.y|0,h;1,é;2,y;extra,1|é|1|0 1 2 extra |true|0|2",
    );
}

/// Made when they are read first, before and after other fields come and go.
#[test]
fn stacks_of_errors() {
    check(
        r#"function fail(n) { const e = new Error('m' + n); if (n & 1) e.code = n; return e; }
         let out;
         for (let i = 0; i < 500; i++) {
             const e = fail(i); const first = typeof e.stack; e.extra = 1; delete e.code;
             out = [first, typeof e.stack, e.stack.split('\n')[0], Object.keys(e).join(), String(e)];
             e.stack = 'mine'; out.push(e.stack);
         }
         const g = new Error('kept'); g.message = 'changed'; out.push(g.stack.split('\n')[0]);
         out.join()"#,
        "string,string,Error: m499,extra,Error: m499,mine,Error: changed",
    );
}

/// An index of a sloppy function's object is its parameter, until something parts them.
#[test]
fn arguments_with_variables() {
    check(
        "function both(a, b) { const s = arguments; a = 5; const r = [s[0], s.length]; s[1] = 7; r.push(b); s.length = 1; r.push(s.length, s[1]); delete s[0]; a = 9; r.push(s[0], 0 in s); s[0] = 4; r.push(a); return r.join('/'); }
         function strict(a, b) { 'use strict'; const s = arguments; a = 5; s[1] = 7; return [s[0], b, s.length, s[1]].join('/'); }
         function rest(a = 1, ...b) { arguments[0] = 8; return [a, arguments[0], arguments.length, b.length].join('/'); }
         function frozen(a) { Object.freeze(arguments); a = 2; return arguments[0]; }
         function fixed(a) { Object.defineProperty(arguments, 0, { writable: false }); a = 2; return arguments[0]; }
         function described(a) { a = 3; return JSON.stringify(Object.getOwnPropertyDescriptor(arguments, 0)); }
         function names() { return Reflect.ownKeys(arguments).map(String).join(); }
         function more() { arguments[5] = 'far'; arguments[1] = 'new'; return Object.keys(arguments).join() + arguments.length + [...arguments].join('-'); }
         let out; for (let i = 0; i < 500; i++) out = [both(1, 2), both(1), strict(1, 2), rest(1, 2, 3), rest(), frozen(1), fixed(1), described(1), names(1, 2), names(), more(1), more(1, 2, 3)];
         out.join(' ')",
        "5/2/7/1/7//false/9 5/1//1/7//false/9 1/2/2/7 1/8/3/2 1/8/0/0 1 1 {\"value\":3,\"writable\":true,\"enumerable\":true,\"configurable\":true} 0,1,length,callee,Symbol(Symbol.iterator) length,callee,Symbol(Symbol.iterator) 0,1,511 0,1,2,531-new-3",
    );
}

#[test]
fn stores_keep_the_thrown_argument_and_the_suspended_value() {
    check(
        r#"
        function put(o, v) { "use strict"; o.link = v; }
        function add(a, n) { a.push({n, owner: a}); }
        function* step(o, a, n) {
            const v = {n}, row = [v, {v, again: v}];
            try {
                put(o, row);
                add(a, n);
                yield row;
            } catch (e) {
                $262.gc();
                yield e;
            }
            $262.gc();
            return row[0] === row[1].again && row[1].v.n === n;
        }
        let seen;
        function fail(v) { seen = v; $262.gc(); throw v; }
        const trap = {set link(v) { fail(v); }};
        const o = {link: null}, a = [];
        for (let k = 0; k < 300; ++k) { put(o, {k}); add(a, k); }
        put(o, o);
        a.push(a);
        $262.gc();
        const out = [o.link === o, a.pop() === a, a[299].owner === a];
        const intercepted = [];
        Object.setPrototypeOf(intercepted, Object.create(Array.prototype, {0: {set: fail}}));
        for (const [target, list] of [[o, a], [trap, a], [o, intercepted]]) {
            const g = step(target, list, 42);
            const first = g.next().value;
            $262.gc();
            out.push(first === (target === o && list === a ? o.link : seen), g.next().value);
        }
        out.push(seen.owner === intercepted, seen.n, a.length);
        out.join()
        "#,
        "true,true,true,true,true,true,true,true,true,true,42,301",
    );
}
