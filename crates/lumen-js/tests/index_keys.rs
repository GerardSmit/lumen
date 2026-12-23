//! Properties whose names are numbers, of objects that are no arrays, and those under symbols.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

/// Under numbers and their texts, added in any order, over what is inherited.
#[test]
fn elements_of_ordinary_objects() {
    check(
        "function get(o, k) { return o[k]; } function put(o, k, v) { o[k] = v; return o[k]; }
         const make = [() => ({}), () => ({ 0: 'z' }), () => ({ a: 1, 2: 'two', b: 2 }), () => Object.create(null), () => Object.create({ 1: 'up', 3: 'above' }), () => new Date(1), () => new Error('e'), () => function () {}, () => new (class { constructor() { this[1] = 'c'; this.x = 1; } })()];
         let out;
         for (let round = 0; round < 120; round++) {
             out = make.map(k => {
                 const o = k(); const r = [];
                 for (const n of [3, 1, 0, '2', '1', 7, -1, 1.5, '01', 4294967294, 4294967295]) { r.push(get(o, n)); r.push(put(o, n, 'v' + n)); }
                 r.push(get(o, '3'), get(o, 3), get(o, '7'), 3 in o, '4' in o, delete o[3], get(o, 3), Object.keys(o).join('+'));
                 return r.join('/');
             });
         }
         out.join(' ')",
        "/v3//v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3//v1/z/v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3//v1//v0/two/v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+a+b+-1+1.5+01+4294967295 /v3//v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 above/v3/up/v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true/above/0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3//v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3//v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3//v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+-1+1.5+01+4294967295 /v3/c/v1//v0//v2/v1/v1//v7//v-1//v1.5//v01//v4294967294//v4294967295/v3/v3/v7/true/false/true//0+1+2+7+4294967294+x+-1+1.5+01+4294967295",
    );
}

/// The indices first and rising, then the names as they were added, then the symbols.
#[test]
fn keys_in_order() {
    check(
        "const s = Symbol('s');
         function listed(o) {
             let names = ''; for (const k in o) names += k + ' ';
             return [names, Object.keys(o).join(), Object.entries(o).join(), Object.values(o).join(), JSON.stringify(o), JSON.stringify({ ...o }), JSON.stringify(Object.assign({}, o)), Reflect.ownKeys(o).map(String).join()].join('|');
         }
         const make = [
             () => { const o = {}; o.b = 1; o[2] = 2; o.a = 3; o[0] = 4; o[s] = 5; o[1] = 6; return o; },
             () => { const o = { x: 1, 10: 1, 9: 2 }; delete o[10]; o[10] = 3; o.y = 4; return o; },
             () => { const o = {}; for (let i = 5; i-- > 0;) o[i] = i; delete o[2]; return o; },
             () => { const o = {}; o[100000] = 'far'; o[3] = 'near'; o.n = 0; o[99999] = 'less'; return o; },
             () => { const o = { 1: 1 }; Object.defineProperty(o, 0, { value: 'hidden', enumerable: false }); o[2] = 2; return o; },
             () => { const o = { 0: 'a', 1: 'b' }; Object.defineProperty(o, 1, { get() { return 'got'; }, enumerable: true }); return o; },
             () => ({ '4294967295': 'name', '4294967294': 'index', '-1': 'minus', '1': 'one', '01': 'text' }),
         ];
         let out; for (let i = 0; i < 200; i++) out = make.map(k => listed(k()));
         out.join('  ')",
        "0 1 2 b a |0,1,2,b,a|0,4,1,6,2,2,b,1,a,3|4,6,2,1,3|{\"0\":4,\"1\":6,\"2\":2,\"b\":1,\"a\":3}|{\"0\":4,\"1\":6,\"2\":2,\"b\":1,\"a\":3}|{\"0\":4,\"1\":6,\"2\":2,\"b\":1,\"a\":3}|0,1,2,b,a,Symbol(s)  9 10 x y |9,10,x,y|9,2,10,3,x,1,y,4|2,3,1,4|{\"9\":2,\"10\":3,\"x\":1,\"y\":4}|{\"9\":2,\"10\":3,\"x\":1,\"y\":4}|{\"9\":2,\"10\":3,\"x\":1,\"y\":4}|9,10,x,y  0 1 3 4 |0,1,3,4|0,0,1,1,3,3,4,4|0,1,3,4|{\"0\":0,\"1\":1,\"3\":3,\"4\":4}|{\"0\":0,\"1\":1,\"3\":3,\"4\":4}|{\"0\":0,\"1\":1,\"3\":3,\"4\":4}|0,1,3,4  3 99999 100000 n |3,99999,100000,n|3,near,99999,less,100000,far,n,0|near,less,far,0|{\"3\":\"near\",\"99999\":\"less\",\"100000\":\"far\",\"n\":0}|{\"3\":\"near\",\"99999\":\"less\",\"100000\":\"far\",\"n\":0}|{\"3\":\"near\",\"99999\":\"less\",\"100000\":\"far\",\"n\":0}|3,99999,100000,n  1 2 |1,2|1,1,2,2|1,2|{\"1\":1,\"2\":2}|{\"1\":1,\"2\":2}|{\"1\":1,\"2\":2}|0,1,2  0 1 |0,1|0,a,1,got|a,got|{\"0\":\"a\",\"1\":\"got\"}|{\"0\":\"a\",\"1\":\"got\"}|{\"0\":\"a\",\"1\":\"got\"}|0,1  1 4294967294 4294967295 -1 01 |1,4294967294,4294967295,-1,01|1,one,4294967294,index,4294967295,name,-1,minus,01,text|one,index,name,minus,text|{\"1\":\"one\",\"4294967294\":\"index\",\"4294967295\":\"name\",\"-1\":\"minus\",\"01\":\"text\"}|{\"1\":\"one\",\"4294967294\":\"index\",\"4294967295\":\"name\",\"-1\":\"minus\",\"01\":\"text\"}|{\"1\":\"one\",\"4294967294\":\"index\",\"4294967295\":\"name\",\"-1\":\"minus\",\"01\":\"text\"}|1,4294967294,4294967295,-1,01",
    );
}

/// Constants, accessors, frozen and closed objects, holes.
#[test]
fn elements_that_are_not_plain() {
    check(
        "function put(o, k, v) { o[k] = v; }
         function strict(o, k, v) { 'use strict'; try { o[k] = v; return 'ok'; } catch (e) { return e.constructor.name; } }
         const make = [
             () => Object.freeze({ 0: 1, 1: 2 }), () => Object.seal({ 0: 1, 1: 2 }), () => Object.preventExtensions({ 0: 1 }),
             () => Object.defineProperty({ 0: 1 }, 1, { value: 'c' }), () => Object.defineProperty({ 0: 1 }, 1, { get() { return 'g'; }, set(v) { this.seen = v; } }),
             () => Object.create(Object.defineProperty({}, 1, { value: 'above' })), () => Object.create({ set 1(v) { this.up = v; } }), () => { const o = { 0: 1, 1: 2, 2: 3 }; delete o[1]; return o; },
         ];
         let out;
         for (let i = 0; i < 300; i++) out = make.map(k => { const o = k(); put(o, 1, 'new'); put(o, 0, 'zero'); return [o[0], o[1], o.seen, o.up, strict(k(), 1, 'x'), strict(k(), 5, 'x'), strict(k(), 0, 'x'), Object.isFrozen(o), Object.keys(o)].join('/'); });
         out.join(' ')",
        "1/2///TypeError/TypeError/TypeError/true/0,1 zero/new///ok/TypeError/ok/false/0,1 zero////TypeError/TypeError/ok/false/0 zero/c///TypeError/ok/ok/false/0 zero/g/new//ok/ok/ok/false/0,seen zero/above///TypeError/ok/ok/false/0 zero///new/ok/ok/ok/false/0,up zero/new///ok/ok/ok/false/0,1,2",
    );
}

/// A site that knows the names of an object asks for its elements by themselves.
#[test]
fn objects_of_one_shape_with_and_without_elements() {
    check(
        r#"function copy(o) { return { ...o }; } function sum(o) { return o.a + (o[0] === undefined ? 10 : o[0]); } function rest({ a, ...more }) { return more; }
         const all = [{ a: 1, b: 2 }, { a: 1, b: 2, 0: 5 }, { 0: 6, 1: 7, a: 1, b: 2 }]; { const o = { a: 1, b: 2 }; o[3] = 4; delete o[3]; all.push(o); }
         let out; for (let i = 0; i < 1500; i++) { const o = all[i % 4]; const c = copy(o); c.b = i; out = JSON.stringify(c) + JSON.stringify(rest(o)) + sum(o) + JSON.stringify(o); }
         let every = ''; for (const o of all) { let r; for (let i = 0; i < 400; i++) r = JSON.stringify(copy(o)) + JSON.stringify(rest(o)) + sum(o) + JSON.stringify(structured(o)); every += r + ' '; }
         function structured(o) { const n = {}; for (const k in o) n[k] = o[k]; return n; }
         out.replace(/"b":\d+/, '') + ' ' + every"#,
        "{\"a\":1,}{\"b\":2}11{\"a\":1,\"b\":2} {\"a\":1,\"b\":2}{\"b\":2}11{\"a\":1,\"b\":2} {\"0\":5,\"a\":1,\"b\":2}{\"0\":5,\"b\":2}6{\"0\":5,\"a\":1,\"b\":2} {\"0\":6,\"1\":7,\"a\":1,\"b\":2}{\"0\":6,\"1\":7,\"b\":2}7{\"0\":6,\"1\":7,\"a\":1,\"b\":2} {\"a\":1,\"b\":2}{\"b\":2}11{\"a\":1,\"b\":2} ",
    );
}

/// Before and after anything reads the prototype of the function.
#[test]
fn functions_and_classes_with_indices() {
    check(
        "function f(n) { this.n = n; } f[0] = 'zero'; f[1] = 'one'; f.named = 2;
         const made = new f(5);
         class C { static 0 = 'static'; static [1]() { return 'method'; } 2 = 'field'; 'three' = 3; 4() { return 'four'; } get 5() { return 'five'; } }
         function read(o, k) { return o[k]; }
         let out;
         for (let i = 0; i < 600; i++) { const c = new C(); out = [read(f, 0), read(f, 1), read(C, 0), read(C, 1)(), read(c, 2), read(c, 4)(), read(c, 5), read(made, 0), Object.keys(c), Object.keys(f)].join('/'); }
         const g = function () {}; g[2] = 1; delete g[2]; g[1] = 'x';
         out + ' ' + made.n + (made instanceof f) + (Object.getPrototypeOf(made) === f.prototype) + Object.getOwnPropertyNames(C).join() + ' ' + g[1] + (g.prototype.constructor === g) + Object.getOwnPropertyNames(function () {}).length",
        "zero/one/static/method/field/four/five//2,three/0,1,named 5truetrue0,1,length,name,prototype xtrue5",
    );
}

/// What the prototype of all objects or of arrays has at an index shows through what is missing.
#[test]
fn indices_on_prototypes() {
    check(
        "function read(o, i) { return o[i]; }
         const o = { 0: 'own' }, list = [1, , 3], none = {};
         const hot = () => { let r; for (let i = 0; i < 1500; i++) r = [read(o, 0), read(o, 1), read(list, 1), read(list, 7), read(none, 1), list.indexOf(undefined), list.join('-'), [...list].join('-')].join('/'); return r; };
         const out = [hot()];
         Object.prototype[1] = 'all'; out.push(hot()); Array.prototype[1] = 'lists'; out.push(hot()); Array.prototype[7] = 'far'; out.push(hot());
         delete Array.prototype[1]; out.push(hot()); delete Object.prototype[1]; delete Array.prototype[7]; out.push(hot());
         Object.defineProperty(Object.prototype, 1, { get() { return typeof this; }, set(v) { this.kept = v; }, configurable: true }); none[1] = 'v'; out.push(hot() + none.kept); delete Object.prototype[1]; out.push(hot());
         out.join(' ')",
        "own/////-1/1--3/1--3 own/all/all//all/-1/1-all-3/1-all-3 own/all/lists//all/-1/1-lists-3/1-lists-3 own/all/lists/far/all/-1/1-lists-3/1-lists-3 own/all/all/far/all/-1/1-all-3/1-all-3 own/////-1/1--3/1--3 own/object/object//object/-1/1-object-3/1-object-3v own/////-1/1--3/1--3",
    );
}

/// An object with few indices far apart, and one that gets dense later.
#[test]
fn elements_next_to_far_ones() {
    check(
        "function get(o, k) { return o[k]; } function put(o, k, v) { o[k] = v; }
         const o = {}; const seen = [];
         for (let i = 0; i < 400; i++) put(o, i * 1000, i);
         let s = 0; for (let i = 0; i < 400; i++) s += get(o, i * 1000) + (get(o, i) === undefined ? 0 : 1); seen.push(s);
         for (let i = 0; i < 1200; i++) put(o, i, -i); s = 0; for (let i = 0; i < 1200; i++) s += get(o, i); seen.push(s, get(o, 1000), get(o, 399000), Object.keys(o).length, Object.keys(o)[1199], Object.keys(o)[1200]);
         for (let i = 0; i < 1200; i += 2) delete o[i]; seen.push(Object.keys(o).length, get(o, 2), get(o, 3), 1001 in o, 1002 in o);
         const back = {}; for (let i = 999; i >= 0; i--) put(back, i, i); seen.push(Object.keys(back).slice(0, 3).join('.'), Object.keys(back).length, get(back, 500));
         const list = [0]; for (let i = 0; i < 300; i++) put(list, i * 7, i); seen.push(list.length, list.indexOf(299), list.filter(v => v).length);
         seen.join()",
        "79801,-719400,-1000,399,1598,1199,2000,998,,-3,true,false,0.1.2,1000,500,2094,2093,299",
    );
}

/// Read, written, added, deleted and inherited, with others of the same description.
#[test]
fn symbols_for_keys() {
    check(
        "const a = Symbol('k'), b = Symbol('k'), it = Symbol.iterator;
         function get(o, k) { return o[k]; } function put(o, k, v) { o[k] = v; return o; } function has(o, k) { return k in o; }
         const make = [() => ({}), () => ({ [a]: 1 }), () => ({ x: 1, [b]: 2, [a]: 3 }), () => Object.create({ [a]: 'up' }), () => [1, 2], () => function () {}, () => new Map(), () => new Error('e'), () => ({ get [a]() { return 'got'; }, set [a](v) { this.set = v; } }), () => Object.freeze({ [a]: 'ice' }), () => 'text', () => 5];
         let out;
         for (let i = 0; i < 300; i++) {
             out = make.map(k => { const o = k(); const r = [get(o, a), get(o, b)]; put(o, a, 'n'); r.push(get(o, a), get(o, b), typeof get(o, it)); if (typeof o === 'object') { r.push(has(o, a), has(o, b), delete o[b], Object.getOwnPropertySymbols(o).length, o.set); } return r.map(String).join('/'); });
         }
         const own = {}; let n = 0; for (let i = 0; i < 2000; i++) { put(own, a, i); put(own, b, get(own, a) + 1); n += get(own, b); }
         const many = {}; for (let i = 0; i < 50; i++) many[Symbol(i)] = i; let sum = 0; for (let k = 0; k < 40; k++) for (const s of Object.getOwnPropertySymbols(many)) sum += get(many, s);
         const walk = { [it]: function* () { yield 1; yield 2; } }; const first = [...walk].join(); put(walk, it, function* () { yield 3; }); const second = [...walk].join();
         const conv = {}; put(conv, Symbol.toPrimitive, () => 42); put(conv, Symbol.toStringTag, 'Tag');
         out.join(' ') + ' ' + n + ' ' + sum + ' ' + first + ' ' + second + ' ' + (conv + 1) + ' ' + Object.prototype.toString.call(conv)",
        "undefined/undefined/n/undefined/undefined/true/false/true/1/undefined 1/undefined/n/undefined/undefined/true/false/true/1/undefined 3/2/n/2/undefined/true/true/true/1/undefined up/undefined/n/undefined/undefined/true/false/true/1/undefined undefined/undefined/n/undefined/function/true/false/true/1/undefined undefined/undefined/n/undefined/undefined undefined/undefined/n/undefined/function/true/false/true/1/function set() { [native code] } undefined/undefined/n/undefined/undefined/true/false/true/1/undefined got/undefined/got/undefined/undefined/true/false/true/1/n ice/undefined/ice/undefined/undefined/true/false/true/1/undefined undefined/undefined/undefined/undefined/function undefined/undefined/undefined/undefined/undefined 2001000 49000 1,2 3 43 [object Tag]",
    );
}
