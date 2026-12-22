const count = 1000000;
const queries = 2500000;
let probes = 0;

function interpolationSearch(a: Int32Array, key: number): number {
    let lo = 0;
    let hi = a.length - 1;
    while (lo <= hi && key >= a[lo] && key <= a[hi]) {
        probes++;
        if (a[hi] === a[lo]) return a[lo] === key ? lo : -1;
        const pos = lo + Math.trunc((key - a[lo]) * (hi - lo) / (a[hi] - a[lo]));
        if (a[pos] === key) return pos;
        if (a[pos] < key) lo = pos + 1;
        else hi = pos - 1;
    }
    return -1;
}

function main(): void {
    const a = new Int32Array(count);
    let seed = 31337;
    let value = 0;
    for (let i = 0; i < a.length; i++) {
        seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
        value += 1 + ((seed >>> 16) % 2000);
        a[i] = value;
    }
    let hits = 0;
    let indexSum = 0;
    for (let q = 0; q < queries; q++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        const unsigned = seed >>> 0;
        const key = (q & 1) !== 0 ? a[unsigned % count] : unsigned % value;
        const index = interpolationSearch(a, key);
        if (index >= 0) {
            hits++;
            indexSum += index;
        }
    }
    console.log(value);
    console.log(hits);
    console.log(probes);
    console.log(indexSum);
}

main();
