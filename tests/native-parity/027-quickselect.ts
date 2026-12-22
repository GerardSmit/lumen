const count = 1000000;
const selects = 12;

function quickSelect(a: Int32Array, k: number): number {
    let lo = 0;
    let hi = a.length - 1;
    while (lo < hi) {
        const pivot = a[lo + ((hi - lo) >>> 1)];
        let i = lo;
        let j = hi;
        while (i <= j) {
            while (a[i] < pivot) i++;
            while (a[j] > pivot) j--;
            if (i <= j) {
                const value = a[i];
                a[i++] = a[j];
                a[j--] = value;
            }
        }
        if (k <= j) hi = j;
        else if (k >= i) lo = i;
        else return a[k];
    }
    return a[k];
}

function main(): void {
    const data = new Int32Array(count);
    const work = new Int32Array(count);
    let seed = 2024;
    for (let i = 0; i < data.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        data[i] = (seed >>> 0) % 50000000;
    }
    let total = 0;
    for (let s = 0; s < selects; s++) {
        const k = Math.trunc(count * (2 * s + 1) / (2 * selects));
        for (let i = 0; i < data.length; i++) work[i] = data[i];
        const value = quickSelect(work, k);
        let below = 0;
        for (const x of work) {
            if (x < value) below++;
        }
        console.log(value);
        total += value * (s + 1) + below;
    }
    console.log(total);
}

main();
