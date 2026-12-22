const a = [null, 2, 4, undefined, "a long string"];
const b = { id: 8 };
const c = { id: 9 };
const other = [b, "another long string", c, b, null, undefined];
function move(slots, values, n) {
    for (let i = 0; i < n; ++i) {
        const k = i % slots.length;
        slots[k] = values[i % values.length];
        slots[k] = slots[k];
        if (i % 7 === 0) slots[k] = { id: i };
    }
}
move(a, other, 540);
const result = [JSON.stringify(a)];
delete a[1];
let reads = 0, sets = 0, previous;
Object.defineProperty(a, 2, { get() { ++reads; return previous; }, set(value) { ++sets; previous = value; } });
move(a, other, 99);
result.push(reads, sets, previous, JSON.stringify(a));
const copy = [a[1], a[2], a[3]];
move(copy, other, 1000);
result.push(copy, b.id, c.id, a[1] === b);
console.log(JSON.stringify(result));
