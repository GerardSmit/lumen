function fill(s: Uint8Array, seed: number, alphabet: number): number {
    for (let i = 0; i < s.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        s[i] = 97 + (seed >>> 0) % alphabet;
    }
    return seed >>> 0;
}

function lcs(a: Uint8Array, b: Uint8Array): number {
    let previous = new Int32Array(b.length + 1);
    let current = new Int32Array(b.length + 1);
    for (let i = 1; i <= a.length; i++) {
        current[0] = 0;
        for (let j = 1; j <= b.length; j++) {
            current[j] = a[i - 1] === b[j - 1]
                ? previous[j - 1] + 1
                : Math.max(previous[j], current[j - 1]);
        }
        const next = previous;
        previous = current;
        current = next;
    }
    return previous[b.length];
}

function main(): void {
    const a = new Uint8Array(4000);
    const b = new Uint8Array(3500);
    let seed = 2463534242;
    let total = 0;
    for (const alphabet of [2, 4, 26]) {
        seed = fill(a, seed, alphabet);
        seed = fill(b, seed, alphabet);
        const length = lcs(a, b);
        console.log(length);
        total += length;
    }
    console.log(total);
}

main();
