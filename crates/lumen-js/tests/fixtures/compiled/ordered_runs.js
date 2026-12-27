function byKey(a, b) { return a.key - b.key; }
for (let round = 0; round < 80; ++round) {
    const items = Array.from({length: 131}, (_, i) => ({key: (130 - i) % 31, i}));
    items.sort(byKey);
    for (let k = 1; k < items.length; ++k) {
        const a = items[k-1], b = items[k];
        if (a.key > b.key || (a.key === b.key && a.i > b.i)) throw "stability";
    }
}
let a = Array.from({length: 96}, (_, i) => 95 - i);
let changed = false;
a.sort((x, y) => {
    if (!changed) { changed = true; a[0] = 1000; a.push(1234); }
    return x - y;
});
console.log([a.length, a[0], a[50], a[95], a[96]].join("|"));
let calls = 0;
try {
    a.sort((x, y) => { if (++calls === 7) { a[25] = 400; throw "stop"; } return y - x; });
} catch (e) { console.log([e, calls, a[0], a[25], a[95]].join("|")); }
const holes = [3, , undefined, 1, , 2];
holes.sort((x, y) => { if (x === undefined || y === undefined) throw "undefined"; return x - y; });
console.log([holes.join(","), 3 in holes, 4 in holes, 5 in holes].join("|"));
