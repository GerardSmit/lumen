//! Values that cross between functions, natives and property keys, in functions that are native code
//! from their first call too.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn decorators_keep_the_original_operations_until_the_first_decorated_class() {
    check(
        "function fail() { throw new Error('unexpected public call'); }
         Object.create = Object.defineProperty = Reflect.apply = fail;
         function mark(value, context) {
             context.metadata.id = 7;
             context.addInitializer(function () { this.ready = true; });
         }
         @mark class Item {}
         [Item[Symbol.metadata].id, Item.ready].join()",
        "7,true",
    );
}

#[test]
fn methods_give_back_a_string_receiver() {
    check(
        "String.prototype.self = function () { 'use strict'; return this; };
         String.prototype.pick = function (x) { 'use strict'; return x; };
         const once = () => 'receiver'.self();
         for (let i = 0; i < 500; i++) { once(); 'receiver'.self(); 'receiver'.pick('argument'); }
         const all = [once(), 'receiver'.self(), 'receiver'.pick('argument'), 'receiver' + 1, 'argument' + 1].join();
         delete String.prototype.self;
         delete String.prototype.pick;
         all",
        "receiver,receiver,argument,receiver1,argument1",
    );
}

#[test]
fn compound_assignment_reuses_the_key_that_get_value_converted() {
    // GetValue updates the reference record. A second conversion in PutValue
    // would throw even though the key would otherwise stay the same.
    check(
        "function update(o) {
             let reads = 0;
             const key = { toString() { if (++reads > 1) throw new Error('converted twice'); return 'x'; } };
             o[key] += 2;
             return o.x;
         }
         let value;
         for (let i = 0; i < 300; i++) value = update({ x: i });
         String(value)",
        "301",
    );
}

#[test]
fn an_object_becomes_a_key_before_the_value_is_read() {
    check(
        "const log = [];
         const key = { toString() { log.push('key'); return 'k' + log.length; } };
         const literal = () => ({ [key]: log.push('value') });
         const member = () => { class C { static [key] = log.push('value'); } return C; };
         const compound = o => { o[key] += 1; o[key]++; return o; };
         const bad = () => { class C { [{ toString() { throw new RangeError('key'); } }]() {} } };
         let shapes = new Set;
         for (let i = 0; i < 300; i++) {
            log.length = 0;
            const a = Object.keys(literal()).join(), b = Object.keys(member()).join();
            const c = JSON.stringify(compound({ k5: 1, k6: 2 }));
            let e; try { bad(); } catch (x) { e = x.name; }
            shapes.add([a, b, c, e, ...log].join());
         }
         [...shapes].join('|')",
        "k1,k3,{\"k5\":2,\"k6\":3},RangeError,key,value,key,value,key,key",
    );
}

#[test]
fn a_loop_head_assigns_through_a_pattern() {
    check(
        "var out = [], a, b, o = {}, seen;
         const pairs = [[1, 2], [3, 4], [5]];
         function sum() {
            let s = 0, x, y, rest;
            const reader = () => x;
            for ([x, y = 10] of pairs) s += x * y + reader();
            for ([x, ...rest] of pairs) s += rest.length;
            for ({ length: x, [0]: y } of pairs) s += x - y;
            for ([o.first, [o.second] = [7]] of [[1, [2]], [3]]) s += o.first + o.second;
            for ({ length: x } in { four: 1, sixsix: 2 }) s += x;
            for ([x = () => s] of [[]]) seen = x.name;
            return s;
         }
         for (let i = 0; i < 400; i++) out.push(sum());
         for ([a, b] of pairs) out.push(a, b);
         out.slice(398).join() + seen + a + b",
        "94,94,1,2,3,4,5,x5undefined",
    );
}

#[test]
fn only_a_canonical_number_is_a_position() {
    check(
        "const keys = ['01', '+1', '1', ' 1', '1.0', '-0', '00', '4294967295'];
         const text = new String('abc'), list = [7, 8], bytes = new Uint8Array([7, 8]);
         const all = on => keys.filter(k => on[k] !== undefined).join();
         const own = on => keys.filter(k => k in Object(on) && Object.hasOwn(on, k)).join();
         const grown = keys.map(k => { const a = []; a[k] = 1; return a.length; }).join();
         const defined = keys.map(k => { const a = []; Object.defineProperty(a, k, { value: 1 }); return a.length; }).join();
         const cut = []; cut['01'] = cut[1] = 5; cut.length = 0;
         bytes['01'] = 3;
         function alias(a, b) { delete arguments['01']; b = 9; return arguments[1]; }
         [all('abc'), all(text), all(list), own('abc'), own(text), grown, defined, Object.keys(cut), Object.keys(bytes), alias(1, 2)].join('|')",
        "1|1|1|1|1|0,0,2,0,0,0,0,0|0,0,2,0,0,0,0,0|01|0,1,01|9",
    );
}

#[test]
fn joins_keep_borrowed_text_and_validate_the_whole_suffix_before_appending() {
    check(
        r#"
        function append(s, a, mid, b) { return s + a + mid + b + '!'; }
        function prefix(n, x) { return n + (x + '.'); }
        function repeat(s) { return s + s + s; }
        const hold = 'ab'.repeat(20);
        let out = '', expected = '', snapshot = '';
        for (let k = 0; k < 500; ++k) {
            const a = k % 2 ? -k : k;
            const b = k % 3 ? k + 1 : k + 0.25;
            const mid = k % 5 ? ':' : '\u00e9';
            out = append(out, a, mid, b);
            expected += [a, mid, b, '!'].join('');
            if (k === 5) snapshot = out;
            if (prefix(a, mid) !== String(a) + mid + '.') throw new Error('prefix');
            if (repeat(hold) !== hold.repeat(3)) throw new Error('alias');
        }
        const shared = append(hold, -0, '\ud83d', '\ude42');
        [out === expected, snapshot === expected.slice(0, snapshot.length), snapshot.length > 0,
         hold === 'ab'.repeat(20), shared === hold + '0\u{1f642}!'].join()
        "#,
        "true,true,true,true,true",
    );
}

#[test]
fn halves_of_a_pair_join_in_every_tier() {
    check(
        "const face = '\\u{1F600}', low = '\\uDE00';
         function join(high) { return high + low; }
         function around(high) { return `<${high}${low}${1}>`; }
         let same = 0, known = 0;
         for (let i = 0; i < 3000; i++) {
           const high = String.fromCharCode(0xD83D);
           if (join(high) === face) same++;
           if (around(high) === '<\\u{1F600}1>' && around(high).length === 5) known++;
         }
         [same, known, '\\uD834' + '\\uDF06' === '\\u{1D306}', ('a' + '\\uD834' + '\\uDF06').length, [...join('\\uD83D')].length].join()",
        "3000,3000,true,3,1",
    );
}
