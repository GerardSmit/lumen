const n = 320;

function decompose(a: Float64Array, perm: Int32Array, size: number): number {
    let swaps = 0;
    for (let i = 0; i < size; i++) perm[i] = i;
    for (let k = 0; k < size; k++) {
        let pivot = k;
        let best = Math.abs(a[k * size + k]);
        for (let i = k + 1; i < size; i++) {
            const value = Math.abs(a[i * size + k]);
            if (value > best) {
                best = value;
                pivot = i;
            }
        }
        if (pivot !== k) {
            for (let j = 0; j < size; j++) {
                const left = k * size + j;
                const right = pivot * size + j;
                const value = a[left];
                a[left] = a[right];
                a[right] = value;
            }
            const value = perm[k];
            perm[k] = perm[pivot];
            perm[pivot] = value;
            swaps++;
        }
        const inv = 1 / a[k * size + k];
        for (let i = k + 1; i < size; i++) {
            const factor = a[i * size + k] * inv;
            a[i * size + k] = factor;
            for (let j = k + 1; j < size; j++) a[i * size + j] -= factor * a[k * size + j];
        }
    }
    return swaps;
}

function solve(lu: Float64Array, perm: Int32Array, b: Float64Array, x: Float64Array, size: number): void {
    for (let i = 0; i < size; i++) {
        let sum = b[perm[i]];
        for (let j = 0; j < i; j++) sum -= lu[i * size + j] * x[j];
        x[i] = sum;
    }
    for (let i = size - 1; i >= 0; i--) {
        let sum = x[i];
        for (let j = i + 1; j < size; j++) sum -= lu[i * size + j] * x[j];
        x[i] = sum / lu[i * size + i];
    }
}

function main(): void {
    const a = new Float64Array(n * n);
    const b = new Float64Array(n);
    const x = new Float64Array(n);
    const perm = new Int32Array(n);
    let seed = 2024;
    for (let i = 0; i < a.length; i++) {
        seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
        a[i] = (seed >>> 9) % 2001 / 1000 - 1;
    }
    for (let i = 0; i < n; i++) b[i] = i % 13 - 6;
    const swaps = decompose(a, perm, n);
    let checksum = 0;
    for (let round = 0; round < 40; round++) {
        b[round]++;
        solve(a, perm, b, x, n);
        for (let i = 0; i < n; i++) checksum += Math.trunc(x[i] * 1000000);
    }
    let diagonal = 0;
    for (let i = 0; i < n; i++) diagonal += Math.sqrt(Math.abs(a[i * n + i]));
    console.log(swaps);
    console.log(checksum);
    console.log(Math.trunc(diagonal * 1000000));
}

main();
