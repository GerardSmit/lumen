class DuplicateResult extends Error {}

function run(a: Int32Array, b: Int32Array, includeDuplicate: boolean): number {
    const items = Array.from(a, (value, index) => ({ id: value * a.length + index, value }));
    if (includeDuplicate) items.push(items[b[0] % a.length]);
    let sum = 0;
    for (let i = 0; i < b.length; i++) {
        const index = b[i] % a.length;
        const id = a[index] * a.length + index + ((i & 1) === 0 ? 0 : a.length);
        let value = -1;
        try {
            let found = false;
            for (const candidate of items) {
                if (candidate.id !== id) continue;
                if (found) throw new DuplicateResult();
                found = true;
                value = candidate.value;
            }
        } catch (error) {
            if (!(error instanceof DuplicateResult)) throw error;
            value = -2;
        }
        sum += (i + 1) * value;
    }
    return sum;
}

function main(): void {
    const a = new Int32Array(257);
    const b = new Int32Array(173);
    let seed = 7104;
    for (const values of [a, b]) {
        for (let i = 0; i < values.length; i++) {
            seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
            values[i] = (seed >>> 16) & 511;
        }
    }
    let checksum = 0;
    for (let rep = 0; rep < 64; rep++) {
        a[rep * 3] ^= rep + 1;
        checksum += run(a, b, (rep & 1) !== 0);
    }
    console.log(checksum);
}

main();
