const count = 1000000;

function longestIncreasing(values: Int32Array, tails: Int32Array): number {
    let length = 0;
    for (const value of values) {
        let lo = 0;
        let hi = length;
        while (lo < hi) {
            const mid = (lo + hi) >>> 1;
            if (tails[mid] < value) lo = mid + 1;
            else hi = mid;
        }
        tails[lo] = value;
        if (lo === length) length++;
    }
    return length;
}

function main(): void {
    const values = new Int32Array(count);
    const tails = new Int32Array(count);
    let seed = 314159;
    for (let i = 0; i < count; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        values[i] = seed >>> 1;
    }
    console.log(longestIncreasing(values, tails));
    for (let i = 0; i < count; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        values[i] = i * 8 + seed % 4096 - 2048;
    }
    console.log(longestIncreasing(values, tails));
    for (let i = 0; i < count; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        values[i] = seed % 1000;
    }
    console.log(longestIncreasing(values, tails));
    console.log(tails[0]);
}

main();
