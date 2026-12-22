const count = 1000000;
const queries = 1500000;

function lowerBound(a: Int32Array, key: number): number {
    let lo = 0;
    let hi = a.length;
    while (lo < hi) {
        const mid = lo + ((hi - lo) >>> 1);
        if (a[mid] < key) lo = mid + 1;
        else hi = mid;
    }
    return lo;
}

function main(): void {
    const a = new Int32Array(count);
    let seed = 99;
    let value = 0;
    for (let i = 0; i < a.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        value += 1 + ((seed >>> 24) & 7);
        a[i] = value;
    }
    const max = a[a.length - 1];
    let hits = 0;
    let positionSum = 0;
    for (let q = 0; q < queries; q++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        const key = (seed >>> 0) % (max + 2);
        const position = lowerBound(a, key);
        if (position < a.length && a[position] === key) hits++;
        positionSum += position;
    }
    console.log(max);
    console.log(hits);
    console.log(positionSum);
}

main();
