//! `Object`, `Object.prototype` and `Function.prototype.bind`, which are declared with `lumen_bind`: they give,
//! throw and run what an ordinary call does, also where a direct call gives up.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn lengths_and_names() {
    check(
        r#"const shown = (o, k) => { const d = Object.getOwnPropertyDescriptor(o, k), f = d.value; return `${f.name}/${f.length}/${d.writable}${d.enumerable}${d.configurable}`; };
         [...['isPrototypeOf', 'propertyIsEnumerable', 'toString', '__defineGetter__', '__defineSetter__', '__lookupGetter__', '__lookupSetter__'].map(k => shown(Object.prototype, k)),
          ...['getOwnPropertyNames', 'getOwnPropertySymbols', 'setPrototypeOf', 'create', 'defineProperty', 'getOwnPropertyDescriptor', 'getOwnPropertyDescriptors', 'freeze', 'seal', 'preventExtensions', 'isExtensible', 'isFrozen', 'isSealed'].map(k => shown(Object, k)),
          shown(Function.prototype, 'bind')].join()"#,
        "isPrototypeOf/1/truefalsetrue,propertyIsEnumerable/1/truefalsetrue,toString/0/truefalsetrue,__defineGetter__/2/truefalsetrue,__defineSetter__/2/truefalsetrue,__lookupGetter__/1/truefalsetrue,__lookupSetter__/1/truefalsetrue,getOwnPropertyNames/1/truefalsetrue,getOwnPropertySymbols/1/truefalsetrue,setPrototypeOf/2/truefalsetrue,create/2/truefalsetrue,defineProperty/3/truefalsetrue,getOwnPropertyDescriptor/2/truefalsetrue,getOwnPropertyDescriptors/1/truefalsetrue,freeze/1/truefalsetrue,seal/1/truefalsetrue,preventExtensions/1/truefalsetrue,isExtensible/1/truefalsetrue,isFrozen/1/truefalsetrue,isSealed/1/truefalsetrue,bind/1/truefalsetrue",
    );
}

#[test]
fn methods_of_every_object() {
    check(
        r#"class Base {}
         const made = new (class extends Base {})(), sym = Symbol.toStringTag;
         const tags = [undefined, null, 1, 'a', true, Symbol(), 1n, {}, [], function () {}, new Error(), new Date(0), /x/, new Proxy([], {}), { [sym]: 'Own' }, { [sym]: 1 }, { get [sym]() { return 'Got'; } }, new Map(), Math];
         let r;
         for (let i = 0; i < 300; i++) {
             r = [
                 Base.prototype.isPrototypeOf(made), made.isPrototypeOf(Base), Object.prototype.isPrototypeOf.call(null, 1), Number.prototype.isPrototypeOf(1),
                 [1].propertyIsEnumerable(0), [1].propertyIsEnumerable('length'), 'ab'.propertyIsEnumerable(1), ({}).propertyIsEnumerable('toString'),
                 ...tags.map(v => Object.prototype.toString.call(v)),
             ];
         }
         r.join()"#,
        "true,false,false,false,true,false,true,false,[object Undefined],[object Null],[object Number],[object String],[object Boolean],[object Symbol],[object BigInt],[object Object],[object Array],[object Function],[object Error],[object Date],[object RegExp],[object Array],[object Own],[object Object],[object Got],[object Map],[object Math]",
    );
}

#[test]
fn errors_of_every_object_come_each_time() {
    check(
        r#"const kind = f => { let r = ''; for (let i = 0; i < 300; i++) { try { f(); r = 'none'; } catch (e) { r = e.name; } } return r; };
         const { proxy, revoke } = Proxy.revocable([], {});
         revoke();
         [
             kind(() => Object.prototype.isPrototypeOf.call(null, {})), kind(() => Object.prototype.propertyIsEnumerable.call(undefined, 'a')),
             kind(() => Object.prototype.toString.call(proxy)), kind(() => ({}).__defineGetter__('a', 1)), kind(() => Object.prototype.__lookupGetter__.call(null, 'a')),
             kind(() => Object.getOwnPropertyNames(null)), kind(() => Object.getOwnPropertySymbols()), kind(() => Object.setPrototypeOf(null, {})),
             kind(() => Object.setPrototypeOf({}, 1)), kind(() => Object.setPrototypeOf(Object.preventExtensions({}), {})), kind(() => Object.create(1)),
             kind(() => Object.create({}, null)), kind(() => Object.defineProperty(1, 'a', {})), kind(() => Object.defineProperty({}, 'a', 1)),
             kind(() => Object.defineProperty(Object.freeze({}), 'a', {})), kind(() => Object.getOwnPropertyDescriptor(null, 'a')),
             kind(() => Object.getOwnPropertyDescriptors(undefined)), kind(() => Object.freeze(new Uint8Array(1))), kind(() => Object.seal(new Uint8Array(1))),
             kind(() => Function.prototype.bind.call({})),
         ].join()"#,
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
    );
}

#[test]
fn accessors_of_annex_b() {
    check(
        r#"let r;
         for (let i = 0; i < 300; i++) {
             const o = {}, child = Object.create(o), get = () => i, set = v => {};
             o.__defineGetter__('a', get);
             o.__defineSetter__('a', set);
             const d = Object.getOwnPropertyDescriptor(o, 'a');
             r = [d.get === get, d.set === set, d.enumerable, d.configurable, child.__lookupGetter__('a') === get, child.__lookupSetter__('a') === set,
                 child.__lookupGetter__('b'), ({ a: 1 }).__lookupGetter__('a'), o.__defineGetter__('b', get)];
         }
         r.map(String).join()"#,
        "true,true,true,true,true,true,undefined,undefined,undefined",
    );
}

#[test]
fn own_keys_of_every_kind() {
    check(
        r#"const s = Symbol('s'), mixed = { b: 1, 2: 2, a: 3, 1: 4, [s]: 5 };
         const view = new Uint8Array(2);
         view.named = 1;
         Object.defineProperty(view, 'length', { value: 9 });
         class Hidden { #x = 1; y = 2; }
         const trapped = new Proxy({}, { ownKeys: () => ['z', s, 'w'] });
         let r;
         for (let i = 0; i < 300; i++) {
             r = [mixed, view, new Hidden(), trapped, 'ab', [7]].map(o => [Object.getOwnPropertyNames(o).join(' '), Object.getOwnPropertySymbols(o).map(String).join(' '), Reflect.ownKeys(Object(o)).map(String).join(' ')].join('|'));
         }
         r.join()"#,
        "1 2 b a|Symbol(s)|1 2 b a Symbol(s),0 1 named length||0 1 named length,y||y,z w|Symbol(s)|z Symbol(s) w,0 1 length||0 1 length,0 length||0 length",
    );
}

#[test]
fn descriptors_of_every_kind() {
    check(
        r#"const shown = d => d === undefined ? 'none' : Object.keys(d).map(k => `${k}=${typeof d[k] === 'function' ? 'f' : d[k]}`).join(' ');
         const all = o => { const d = Object.getOwnPropertyDescriptors(o); return Reflect.ownKeys(d).map(k => `${String(k)}:${shown(d[k])}`).join(';'); };
         const mapped = (function (a) { a = 2; return arguments; })(1);
         let r;
         for (let i = 0; i < 300; i++) {
             const o = { x: i & 0, get y() { return 1; } };
             r = [
                 shown(Object.getOwnPropertyDescriptor(o, 'x')), shown(Object.getOwnPropertyDescriptor(o, 'y')), shown(Reflect.getOwnPropertyDescriptor(o, 'x')),
                 shown(Object.getOwnPropertyDescriptor(o, 'z')), shown(Object.getOwnPropertyDescriptor('ab', 1)), shown(Object.getOwnPropertyDescriptor(new Uint8Array([5]), 0)),
                 all(o), all(new Uint8Array([5])), shown(Object.getOwnPropertyDescriptors(mapped)[0]), Object.getPrototypeOf(Object.getOwnPropertyDescriptor(o, 'x')) === Object.prototype,
             ];
         }
         r.join()"#,
        "value=0 writable=true enumerable=true configurable=true,get=f set=undefined enumerable=true configurable=true,value=0 writable=true enumerable=true configurable=true,none,value=b writable=false enumerable=true configurable=false,value=5 writable=true enumerable=true configurable=true,x:value=0 writable=true enumerable=true configurable=true;y:get=f set=undefined enumerable=true configurable=true,0:value=5 writable=true enumerable=true configurable=true,value=2 writable=true enumerable=true configurable=true,true",
    );
}

#[test]
fn definitions_read_everything_first() {
    check(
        r#"const log = [];
         const described = name => ({ get value() { log.push(name); return name; }, get enumerable() { log.push(name + ' e'); return true; } });
         const key = { toString() { log.push('key'); return 'k'; } };
         let first, r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const o = Object.defineProperty({}, key, described('one'));
             const made = Object.create(null, { a: described('a'), b: described('b') });
             let failed;
             const target = {};
             try { Object.defineProperties(target, { a: { value: 1 }, b: 1 }); } catch (e) { failed = e.name; }
             try { Object.defineProperty(null, key, described('never')); } catch (e) {}
             r = [o.k, Object.keys(made).join(''), failed, Object.getOwnPropertyNames(target).length, log.join('/')].join();
             if (i === 0) first = r; else if (first !== r) throw new Error(`${r} is not ${first}`);
         }
         first"#,
        "one,ab,TypeError,0,key/one e/one/a e/a/b e/b",
    );
}

#[test]
fn shortening_an_array_that_keeps_an_element() {
    check(
        r#"let r;
         for (let i = 0; i < 300; i++) {
             const a = [0, 1, 2, 3];
             Object.defineProperty(a, 1, { configurable: false });
             let name;
             try { Object.defineProperty(a, 'length', { value: 0 }); } catch (e) { name = e.name; }
             const b = Object.defineProperty([0, 1], 'length', { value: 1 });
             r = [name, a.length, b.length];
         }
         r.join()"#,
        "TypeError,2,1",
    );
}

#[test]
fn parents() {
    check(
        r#"const log = [];
         const proxy = new Proxy({}, { setPrototypeOf(t, p) { log.push('set'); return Reflect.setPrototypeOf(t, p); } });
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const parent = { p: 1 }, o = {};
             r = [Object.setPrototypeOf(o, parent) === o, o.p, Object.setPrototypeOf(1, null), Object.setPrototypeOf(proxy, parent) === proxy, log.join(),
                 Object.create(parent).p, Object.getPrototypeOf(Object.create(null))];
         }
         r.map(String).join()"#,
        "true,1,1,true,set,1,null",
    );
}

#[test]
fn integrity_levels() {
    check(
        r#"const log = [];
         const traced = () => new Proxy({ a: 1 }, {
             preventExtensions(t) { log.push('prevent'); return Reflect.preventExtensions(t); },
             defineProperty(t, k, d) { log.push(`define ${k} ${Object.keys(d).join(' ')}`); return Reflect.defineProperty(t, k, d); },
         });
         const state = o => [Object.isExtensible(o), Object.isSealed(o), Object.isFrozen(o)].map(Number).join('');
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const frozen = Object.freeze([1]), sealed = Object.seal({ a: 1 }), closed = Object.preventExtensions({ a: 1 }), p = traced();
             Object.freeze(p);
             const view = new Uint8Array(1);
             try { Object.freeze(view); } catch (e) {}
             r = [state(frozen), state(sealed), state(closed), state({}), state(1), state(p), state(view), Object.freeze(1), log.join('/')];
         }
         r.join()"#,
        "011,010,000,100,011,011,000,1,prevent/define a writable configurable",
    );
}

#[test]
fn bound_functions() {
    check(
        r#"function add(a, b, c) { return `${this.n} ${a} ${b} ${c}`; }
         class Point { constructor(x) { this.x = x; } }
         const log = [];
         const watched = new Proxy(add, { get(t, k) { log.push(String(k)); return Reflect.get(t, k); } });
         const receiver = { n: 'r' };
         let r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const one = add.bind(receiver, 1), two = one.bind(null, 2), P = Point.bind(null, 5), none = add.bind();
             watched.bind(receiver);
             r = [one(2, 3), two(3), one.name, one.length, two.name, two.length, new P().x, new P() instanceof Point, none.length, log.join(' ')];
         }
         r.join()"#,
        "r 1 2 3,r 1 2 3,bound add,2,bound bound add,1,5,true,3,bind length name",
    );
}
