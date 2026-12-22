function scan(tiles, names, records) {
    let count = 0, stock = 0, last;
    for (let i = 0; i < tiles.length; ++i) {
        const cell = tiles[i];
        if (cell) count += cell.kind === "bird" ? 7 : 1;
        if (tiles[i]?.kind === "tree") last = i;
        for (const k of names) stock += records[i][k];
    }
    return [count, stock, last];
}
const tiles = [null, { kind: "tree" }, false, { kind: "bird" }, 0, "tree", undefined];
const records = tiles.map((_, i) => ({ a: i + 1, b: i * 2 }));
let calls = 0;
Object.defineProperty(tiles, 2, { get() {
    ++calls;
    tiles[3] = { kind: calls % 3 === 0 ? "tree" : "bird" };
    return calls % 2 ? null : tiles[1];
} });
let result = [];
for (let i = 0; i < 80; ++i) {
    result.push(scan(tiles, i % 2 ? ["a", "b"] : ["b"], records));
}
console.log(JSON.stringify([result, calls]));
