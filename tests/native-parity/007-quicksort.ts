const count = 600000;

function insertionSort(a: Int32Array, lo: number, hi: number): void {
    for (let i = lo + 1; i <= hi; i++) {
        const value = a[i];
        let j = i - 1;
        while (j >= lo && a[j] > value) {
            a[j + 1] = a[j];
            j--;
        }
        a[j + 1] = value;
    }
}

function quicksort(a: Int32Array, lo: number, hi: number): void {
    while (hi - lo > 16) {
        const mid = lo + ((hi - lo) >>> 1);
        const pivot = a[mid];
        let i = lo;
        let j = hi;
        while (i <= j) {
            while (a[i] < pivot) i++;
            while (a[j] > pivot) j--;
            if (i <= j) {
                const value = a[i];
                a[i] = a[j];
                a[j] = value;
                i++;
                j--;
            }
        }
        if (j - lo < hi - i) {
            quicksort(a, lo, j);
            lo = i;
        } else {
            quicksort(a, i, hi);
            hi = j;
        }
    }
    insertionSort(a, lo, hi);
}

function main(): void {
    const a = new Int32Array(count);
    let seed = 2463534242;
    for (let i = 0; i < count; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        a[i] = (seed >>> 0) % 1000000;
    }
    quicksort(a, 0, count - 1);
    let sorted = true;
    for (let i = 1; i < count; i++) {
        if (a[i - 1] > a[i]) sorted = false;
    }
    let checksum = 0;
    for (let i = 0; i < count; i++) checksum = (checksum * 31 + a[i]) % 1000000007;
    console.log(sorted ? "True" : "False");
    console.log(a[0]);
    console.log(a[count / 2]);
    console.log(a[count - 1]);
    console.log(checksum);
}

main();
