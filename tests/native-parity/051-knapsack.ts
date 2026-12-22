const items = 500;
const capacity = 50000;

function knapsack(weights: Int32Array, values: Int32Array, count: number, limit: number, best: Int32Array): number {
    for (let c = 0; c <= limit; c++) best[c] = 0;
    for (let i = 0; i < count; i++) {
        const weight = weights[i];
        const value = values[i];
        for (let c = limit; c >= weight; c--) {
            const candidate = best[c - weight] + value;
            if (candidate > best[c]) best[c] = candidate;
        }
    }
    return best[limit];
}

function main(): void {
    const weights = new Int32Array(items);
    const values = new Int32Array(items);
    const best = new Int32Array(capacity + 1);
    let seed = 42;
    for (let i = 0; i < items; i++) {
        seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
        weights[i] = 1 + (seed >>> 16) % 1000;
        seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
        values[i] = 1 + (seed >>> 16) % 1000 + (weights[i] >>> 1);
    }
    console.log(knapsack(weights, values, items, capacity, best));
    console.log(best[capacity / 2]);
    console.log(best[capacity / 10]);
    console.log(knapsack(weights, values, items / 2, capacity / 2, best));
}

main();
