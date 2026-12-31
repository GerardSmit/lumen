//! Built-ins declared with `lumen_bind` that native code calls directly: they give, throw and run what an
//! ordinary call does, also where the direct call gives up.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn elements_of_every_kind() {
    check(
        r#"const view = new DataView(new ArrayBuffer(24), 4, 16);
         const kinds = ['Int8', 'Uint8', 'Int16', 'Uint16', 'Int32', 'Uint32', 'Float16', 'Float32'];
         const each = kinds.map(k => new Function('view', 'at', 'v', 'little', `view.set${k}(at, v, little); return view.get${k}(at, little) + '/' + view.get${k}(at)`));
         const big = (at, v, little) => { view.setBigInt64(at, v, little); return `${view.getBigInt64(at, little)}/${view.getBigUint64(at)}`; };
         const float = (at, v, little) => { view.setFloat64(at, v, little); return view.getFloat64(at, little); };
         let r;
         for (let i = 0; i < 400; i++) r = [...each.map(f => f(view, 3, -258.5, true)), float(1, 0.1, true), float(1, -0.1), big(8, -2n, false), view.byteLength, view.byteOffset, view.buffer.byteLength];
         r.join()"#,
        "-2/-2,254/254,-258/-258,65278/65278,-258/-16842753,4294967038/4278124543,-258.5/0.00020933151245117188,-258.5/5.924021487797844e-39,0.1,-0.1,-2/18446744073709551614,16,4,24",
    );
}

#[test]
fn errors_come_from_an_ordinary_call_each_time() {
    check(
        "const view = new DataView(new ArrayBuffer(8)), gone = new DataView(new ArrayBuffer(8));
         gone.buffer.transfer();
         const kind = f => { let r = ''; for (let i = 0; i < 300; i++) { try { f(); r = 'none'; } catch (e) { r = `${e.name} ${/getInt8|setInt8|byteLength|getBigInt64|setBigInt64/.test(e.stack)}`; } } return r; };
         const length = Object.getOwnPropertyDescriptor(DataView.prototype, 'byteLength').get;
         [
             kind(() => view.getInt8(8)), kind(() => view.getInt8(-1)), kind(() => view.setInt8(8, 1)), kind(() => gone.getInt8(0)),
             kind(() => DataView.prototype.getInt8.call({}, 0)), kind(() => length.call([])), kind(() => gone.byteLength),
             kind(() => view.setBigInt64(0, 1)), kind(() => view.getInt8(Symbol())), kind(() => view.setInt8(0, 1n)), kind(() => view.getInt8()),
         ].join()",
        "RangeError true,RangeError true,RangeError true,TypeError true,TypeError true,TypeError true,TypeError true,TypeError true,TypeError true,TypeError true,none",
    );
}

/// The receiver is checked first, then the arguments convert in order, once.
#[test]
fn arguments_convert_once_and_in_order() {
    check(
        "const log = [];
         const n = (name, v) => ({ valueOf() { log.push(name); return v; } });
         const view = new DataView(new ArrayBuffer(8));
         const put = (view, at, v, little) => { view.setInt16(at, v, little); return view.getInt16(at, little); };
         const failing = { valueOf() { log.push('fails'); throw new RangeError('mine'); } };
         const tried = f => { try { return f(); } catch (e) { return e.message; } };
         let first, r;
         for (let i = 0; i < 400; i++) {
             log.length = 0;
             r = [put(view, n('at', 2), n('v', 7), n('little', 0)), put(view, 4, n('w', 8), true)];
             r.push(tried(() => view.setInt16(n('x', 0), failing)), tried(() => DataView.prototype.setInt16.call(1, n('never', 0), 1)));
             r.push(log.join(' '));
             if (i === 0) first = r.join(); else if (first !== r.join()) throw new Error(`${r} is not ${first}`);
         }
         first",
        "7,8,mine,receiver is not a DataView,at v at w x fails",
    );
}

/// What an argument converts by may take the buffer away, or stop generators on its way.
#[test]
fn conversions_that_run_script_code() {
    check(
        "const results = [];
         for (let i = 0; i < 300; i++) {
             const buffer = new ArrayBuffer(8), view = new DataView(buffer);
             let r;
             try { view.setInt32(0, { valueOf() { buffer.transfer(); return 1; } }); r = 'set'; } catch (e) { r = e.name; }
             results[0] = r;
         }
         function* counting() { let i = 0; while (true) yield i++; }
         const steps = counting(), view = new DataView(new ArrayBuffer(8));
         const at = { valueOf() { return steps.next().value & 7; } };
         let sum = 0;
         for (let i = 0; i < 8; i++) view.setUint8(i, i);
         for (let i = 0; i < 800; i++) sum += view.getUint8(at);
         results.push(sum, steps.next().value);
         results.join()",
        "TypeError,2800,800",
    );
}

#[test]
fn functions_of_reflect() {
    check(
        "const log = [];
         const handler = {
             get(t, k, r) { log.push(`get ${String(k)} ${r === proxy}`); return Reflect.get(t, k, r); },
             set(t, k, v, r) { log.push(`set ${typeof k} ${r === proxy}`); return false; },
             has(t, k) { log.push('has'); return k in t; },
             ownKeys(t) { log.push('keys'); return ['a']; },
         };
         const plain = { a: 1, get b() { return this.a + 1; }, 7: 'seven' }, proxy = new Proxy(plain, handler), sign = Symbol('sign');
         const fixed = Object.freeze({ a: 1 });
         const tried = f => { try { return f(); } catch (e) { return `${e.name} ${e.message}`; } };
         function each() {
             'use strict';
             const o = Object.create(plain, { c: { value: 3, configurable: true } });
             return [
                 Reflect.get(o, 'a'), Reflect.get(o, 'b', { a: 10 }), Reflect.get(o, 7), Reflect.get(o, 'none'), Reflect.get('text'.split(''), 1), Reflect.get([1, 2], 'length'),
                 Reflect.get(proxy, 'a'), Reflect.get(o, sign), Reflect.has(o, 'a'), Reflect.has(o, sign), Reflect.has(proxy, 'z'),
                 Reflect.set(o, 'a', 5), o.a, plain.a, Reflect.set(o, 'c', 1), Reflect.set(fixed, 'a', 2), Reflect.set(proxy, sign, 1), Reflect.set(proxy, 'q', 1),
                 Reflect.ownKeys(o).join('+'), Reflect.ownKeys(proxy).join('+'), Reflect.getOwnPropertyDescriptor(o, 'c').value,
                 Reflect.deleteProperty(o, 'c'), 'c' in o, Reflect.deleteProperty(fixed, 'a'), Reflect.getPrototypeOf(o) === plain, Reflect.setPrototypeOf(o, null),
                 Reflect.getPrototypeOf(o), Reflect.isExtensible(o), Reflect.preventExtensions(o), Reflect.isExtensible(o), Reflect.defineProperty(o, 'n', { value: 1 }),
                 tried(() => Reflect.get(1, 'a')), tried(() => Reflect.setPrototypeOf(o, 1)), tried(() => Reflect.has()), tried(() => Reflect.deleteProperty(1, { toString() { log.push('never'); } })),
             ].join();
         }
         let first, steps;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             const r = each();
             if (i === 0) { first = r; steps = log.join(); } else if (first !== r || steps !== log.join()) throw new Error(`${r} ${log} is not ${first} ${steps}`);
         }
         first + ' ' + steps",
        "1,11,seven,,e,2,1,,true,false,false,true,5,1,false,false,false,false,c+a,a,3,true,false,false,true,true,,true,true,false,false,TypeError Reflect.get called on non-object,TypeError prototype must be an object or null,TypeError Reflect.has called on non-object,TypeError Reflect.deleteProperty called on non-object get a true,has,set symbol true,set string true,keys",
    );
}
