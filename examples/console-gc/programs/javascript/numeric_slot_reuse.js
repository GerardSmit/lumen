// The general path encounters both text and numbers. A later iteration
// can return to the scalar path with references still in dead slots.
function accumulate(values) {
    let sum = 0;
    for (let i = 0; i < values.length; ++i) {
        let x = values[i];
        const old = x++;
        if (typeof old === "string") sum += old.length;
        sum += x * x + 0.5;
    }
    return sum;
}
console.log(accumulate([1, 2, "3", 4, -1, "7", 9]));
// These values exceed the inline string limit and own heap references.
console.log(accumulate(["00000000003", 2, 1, "00000000007", 5, 6, 8]));

function replaceOwner(p, n) {
    let total = 0;
    for (let i = 0; i < n; i++) {
        if (i % 3 === 0) p = { value: i + 2 };
        if (typeof p === "object") p = p.value;
        p++;
        total += p;
    }
    return total;
}
console.log(replaceOwner({ value: -1 }, 19), replaceOwner(0, 0));

function recurrence(x, n) {
    let a = 1, b = 0;
    while (n > 0) {
        const next = a * x - b;
        b = a;
        a = next;
        n--;
    }
    return a + b;
}
console.log(recurrence(1.5, 9), recurrence(2, 20), recurrence(-1, 0));

function rotate(x, r) {
    return ((x >>> r) | (x << (32 - r))) ^ 0x80000000;
}
console.log(rotate(-1.5, 32), rotate(0x80001000, -1), rotate(NaN, 0));
console.log(rotate(4294967299.75, 35), rotate(Infinity, 8), rotate("257", 1));
function invert(x) { return ~x; }
console.log(invert(-1.5), invert(0x80000000), invert(1e21), invert(NaN), invert("5"));

function updateList(values) {
    let total = 0;
    for (let i = 0; i < values.length; i++) {
        values[i] = values[i] * 2 + i;
        total += values[i];
    }
    return total;
}
console.log(updateList([1, 2, 3, 4]), updateList([1, "00000000002", 3, 4]));
const holes = [1, , 3, 4];
console.log(Number.isNaN(updateList(holes)), holes[0], holes[3]);
