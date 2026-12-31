//! The methods of typed arrays and buffers that are declared with `lumen_bind`, or work on the bytes of the
//! elements, and the getter `RegExp.prototype.flags`.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn elements_are_searched_and_read() {
    check(
        "const bytes = new Uint8Array([1, 2, 3, 2, 1]);
         const floats = new Float32Array([0.5, NaN, -0, 2]);
         const bigs = new BigInt64Array([5n, -1n, 5n]);
         let r;
         for (let i = 0; i < 300; i++) {
             r = [
                 bytes.at(0), bytes.at(-1), bytes.at(5), bytes.at(), bytes.at(1.9),
                 bytes.indexOf(2), bytes.indexOf(2, 2), bytes.indexOf(2, -1), bytes.indexOf(2, Infinity), bytes.indexOf('2'), bytes.indexOf(258),
                 bytes.lastIndexOf(2), bytes.lastIndexOf(2, 2), bytes.lastIndexOf(1, -2), bytes.lastIndexOf(1, -6), bytes.lastIndexOf(1, undefined),
                 bytes.includes(3), bytes.includes(3, 3), bytes.includes(undefined),
                 floats.indexOf(NaN), floats.includes(NaN), floats.lastIndexOf(NaN), floats.indexOf(0), floats.lastIndexOf(0),
                 bigs.indexOf(5n), bigs.lastIndexOf(5n), bigs.indexOf(5), bigs.includes(-1n), bigs.includes(2n ** 64n - 1n), bigs.at(1),
             ];
         }
         r.join()",
        "1,1,,1,2,1,3,-1,-1,-1,-1,3,1,0,-1,0,true,false,false,-1,true,-1,2,2,0,2,-1,true,false,-1",
    );
}

#[test]
fn elements_are_joined() {
    check(
        "const floats = new Float64Array([0.1, -0, 1e21, NaN, -Infinity]);
         let r;
         for (let i = 0; i < 300; i++) {
             r = [
                 new Uint8Array([1, 2]).join(), new Int8Array([-1, 5]).join(''), floats.join(' '), new Uint8Array(0).join(),
                 new BigUint64Array([2n ** 64n - 1n, 0n]).join('+'), new Uint8Array(3).join(null), new Uint8Array(2).join(undefined),
             ];
         }
         r.join(';')",
        "1,2;-15;0.1 0 1e+21 NaN -Infinity;;18446744073709551615+0;0null0null0;0,0",
    );
}

#[test]
fn elements_of_every_kind_are_reordered() {
    check(
        "const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array];
         let r;
         for (let i = 0; i < 300; i++) {
             r = kinds.map(K => {
                 const big = K.name.startsWith('Big');
                 const list = [3, 1, 4, 1, 5].map(n => big ? BigInt(n) : n);
                 const a = new K(list), b = a.toReversed(), c = a.with(-1, big ? 9n : 9), d = a.toSorted();
                 const same = a.reverse() === a && a.join('') === b.join('') && b instanceof K;
                 const sorted = a.sort() === a && a.join('') === d.join('');
                 return [same, sorted, b.join(''), c.join(''), d.join(''), a.copyWithin(0, 3).join('')].join(' ');
             });
         }
         [...new Set(r)].join()",
        "true true 51413 31419 11345 45345",
    );
}

#[test]
fn floats_sort_with_signed_zeros_and_nans() {
    check(
        "let r;
         const signs = a => Array.from(a, n => Object.is(n, -0) ? '-0' : String(n)).join(' ');
         for (let i = 0; i < 300; i++) {
             r = [Float32Array, Float64Array].map(K => {
                 const a = new K([NaN, 0, Infinity, -0, -1, -Infinity, 1]);
                 return signs(a.toSorted()) + ';' + signs(a.sort());
             });
             r.push(new Int8Array([1, -1, 127, -128]).sort().join(' '), new Int16Array([256, -2, 1]).toSorted().join(' '));
         }
         [...new Set(r)].join()",
        "-Infinity -1 -0 0 1 Infinity NaN;-Infinity -1 -0 0 1 Infinity NaN,-128 -1 1 127,-2 1 256",
    );
}

#[test]
fn views_reach_only_their_own_elements() {
    check(
        "let r;
         for (let i = 0; i < 300; i++) {
             const all = new Uint16Array([9, 1, 2, 3, 9]), part = all.subarray(1, 4);
             r = [part.reverse().join(''), all.join(''), part.sort().join(''), all.join(''), part.copyWithin(1, 0).join(''), all.join(''), part.indexOf(9), part.includes(9)];
         }
         r.join()",
        "321,93219,123,91239,112,91129,-1,false",
    );
}

#[test]
fn errors_come_each_time() {
    check(
        "const gone = new Uint8Array(2);
         gone.buffer.transfer();
         const fixed = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
         const kind = f => { let r = ''; for (let i = 0; i < 300; i++) { try { f(); r = 'none'; } catch (e) { r = e.name; } } return r; };
         const p = Object.getPrototypeOf(Uint8Array.prototype);
         const names = ['at', 'with', 'indexOf', 'lastIndexOf', 'includes', 'join', 'reverse', 'toReversed', 'copyWithin'];
         [
             ...new Set(names.map(n => kind(() => p[n].call([1], 0, 0)) + ' ' + kind(() => gone[n](0, 0)))),
             kind(() => fixed.reverse()), kind(() => fixed.copyWithin(0, 1)), kind(() => fixed.sort()), kind(() => fixed.toReversed()),
             kind(() => new Uint8Array(2).with(2, 0)), kind(() => new Uint8Array(2).with(-3, 0)), kind(() => new BigInt64Array(2).with(0, 1)),
             kind(() => new Uint8Array(2).at(1n)), kind(() => new Uint8Array(2).indexOf(0, Symbol())),
         ].join()",
        "TypeError TypeError,TypeError,TypeError,TypeError,none,RangeError,RangeError,TypeError,TypeError,TypeError",
    );
}

#[test]
fn arguments_convert_once_and_in_order() {
    check(
        "const log = [];
         const n = (name, v) => ({ valueOf() { log.push(name); return v; }, toString() { log.push(name); return String(v); } });
         const a = new Uint8Array([1, 2, 3, 4]);
         let first, r;
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             r = [
                 a.at(n('at', 1)), a.with(n('i', 0), n('v', 7)).join(''), a.indexOf(n('never', 1), n('from', 0)),
                 a.lastIndexOf(4, n('last', 3)), a.includes(4, n('inc', 0)), a.join(n('sep', '-')),
                 a.copyWithin(n('to', 0), n('start', 0), n('end', 4)).join(''), new Uint8Array(0).indexOf(1, n('empty', 0)),
             ];
             r.push(log.join(' '));
             if (i === 0) first = r.join(); else if (first !== r.join()) throw new Error(`${r} is not ${first}`);
         }
         first",
        "2,7234,-1,3,true,1-2-3-4,1234,-1,at i v from last inc sep to start end",
    );
}

#[test]
fn conversions_that_take_elements_away() {
    check(
        "const run = (length, f) => {
             const buffer = new ArrayBuffer(length, { maxByteLength: 8 }), a = new Uint8Array(buffer);
             for (let i = 0; i < length; i++) a[i] = i + 1;
             const shrink = v => ({ valueOf() { buffer.resize(2); return v; }, toString() { buffer.resize(2); return String(v); } });
             try { return String(f(a, shrink)); } catch (e) { return e.name; }
         };
         let r;
         for (let i = 0; i < 300; i++) {
             r = [
                 run(4, (a, s) => a.includes(undefined, s(0))), run(4, (a, s) => a.indexOf(3, s(0))), run(4, (a, s) => a.lastIndexOf(2, s(3))),
                 run(4, (a, s) => a.join(s('-'))), run(4, (a, s) => a.with(0, s(9)).join('')), run(4, (a, s) => a.with(3, s(9))),
                 run(4, (a, s) => a.copyWithin(0, s(1)).join('')), run(4, (a, s) => a.copyWithin(0, s(4)).join('')),
                 run(4, (a, s) => a.at(s(3))),
             ];
         }
         r.join()",
        "true,-1,1,1-2--,9200,RangeError,22,12,undefined",
    );
}

#[test]
fn new_views_are_of_the_realms_own_kind() {
    check(
        "const own = Uint8Array;
         let r;
         for (let i = 0; i < 300; i++) {
             const a = new own([2, 1]);
             globalThis.Uint8Array = function () { throw new Error('not this'); };
             r = [a.toReversed(), a.with(0, 3), a.toSorted(), a.toSorted((x, y) => x - y)].map(v => `${Object.getPrototypeOf(v) === own.prototype} ${v.join('')}`);
             globalThis.Uint8Array = own;
         }
         r.join()",
        "true 12,true 31,true 12,true 12",
    );
}

#[test]
fn lengths_and_names() {
    check(
        "const p = Object.getPrototypeOf(Uint8Array.prototype);
         const names = ['at', 'with', 'indexOf', 'lastIndexOf', 'includes', 'join', 'reverse', 'toReversed', 'copyWithin'];
         names.map(n => `${p[n].name} ${p[n].length}`).concat(`${ArrayBuffer.isView.name} ${ArrayBuffer.isView.length}`).join()",
        "at 1,with 2,indexOf 1,lastIndexOf 1,includes 1,join 1,reverse 0,toReversed 0,copyWithin 2,isView 1",
    );
}

#[test]
fn views_are_told_from_the_rest() {
    check(
        "const all = [new Uint8Array(1), new DataView(new ArrayBuffer(1)), new ArrayBuffer(1), [], {}, 1, undefined];
         let r;
         for (let i = 0; i < 300; i++) r = [...all.map(ArrayBuffer.isView), ArrayBuffer.isView()];
         r.join()",
        "true,true,false,false,false,false,false,false",
    );
}

#[test]
fn flags_are_told() {
    check(
        "let r;
         const own = /a/g, log = [];
         Object.defineProperty(own, 'sticky', { get() { log.push('sticky'); return true; } });
         class Sub extends RegExp { get global() { return true; } }
         for (let i = 0; i < 300; i++) {
             log.length = 0;
             r = [/a/.flags, /a/ymig.flags, new RegExp('a', 'vds').flags, own.flags, log.length, new Sub('a', 'i').flags, RegExp.prototype.flags];
         }
         const flags = /a/i;
         const before = flags.flags;
         Object.defineProperty(RegExp.prototype, 'multiline', { get: () => true, configurable: true });
         r.push(before, flags.flags);
         r.join()",
        ",gimy,dsv,gy,1,gi,,i,im",
    );
}

#[test]
fn own_properties_that_hide_inherited_ones_are_listed() {
    check(
        "const a = new Uint8Array(1);
         Object.defineProperty(a, 'length', { value: 9, enumerable: true });
         [Object.keys(a), Object.values(a), JSON.stringify(a)].join()",
        "0,length,0,9,{\"0\":0,\"length\":9}",
    );
}
