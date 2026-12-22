const top = 18446744073709551615n;
const more = top + 1n;
console.log(typeof top, top.toString(), more.toString(), (more - top).toString());
console.log((top >> 63n).toString(), (top << 1n).toString(), (top >> 64n).toString());
console.log((top / 3n).toString(), (top % 7n).toString(), (1n - top).toString());
console.log(0n ? 7 : 9, 1n === 1, 1n == 1, top > 9223372036854775808n);
const keys = new Map();
keys.set(1, 'number');
keys.set(1n, 'big');
keys.set(top, 'top');
console.log(keys.get(1), keys.get(more - top), keys.get(more - 1n));

function twoUses(x) {
    const product = x * 37n;
    const low = BigInt.asUintN(8, product);
    return (product >> 8n) + low;
}
function narrow(x, width) {
    return BigInt.asUintN(width, x * 7n - 23n);
}
console.log(twoUses(top).toString(), narrow(top, 0).toString(), narrow(top, 9).toString());
console.log(narrow(top, 64).toString(), narrow(top, 65).toString(), narrow(1n, 64).toString());
try { narrow(top, -1); } catch (e) { console.log('width'); }
const save = BigInt.asUintN;
BigInt.asUintN = (width, full) => full >> 64n;
console.log(narrow(top, 64).toString());
BigInt.asUintN = save;
console.log(narrow(top, 64).toString());

let state = 0n;
function advance(step) {
    state = state + step;
    return state + 2n;
}
console.log(advance(1n).toString(), advance(2n).toString());
state = top - 1n;
console.log(advance(1n).toString(), state.toString());

function convert(value) { return Number(BigInt(value) + 1n); }
console.log(convert(4), convert(8));
const savedNumber = Number;
Number = x => 41;
console.log(convert(8));
Number = savedNumber;
console.log(convert(8));
try { convert(1.5); } catch (e) { console.log('fraction'); }
try { console.log(1n + 1); } catch (e) { console.log('mixed'); }

function choose(k, alias) {
    let value = alias;
    try {
        for (let i = 0; i < k; i++) {
            const previous = value;
            value = i % 2 ? { tag: i, ref: alias } : top - BigInt(i);
            if (i === 6) throw previous;
        }
    } catch (e) {
        return e.ref === alias ? e.tag : -2;
    }
    return typeof value === 'bigint' ? Number(value & 255n) : value.tag;
}
const stable = { tag: -3 };
console.log(choose(0, stable), choose(3, stable), choose(6, stable), choose(8, stable), stable.tag);
