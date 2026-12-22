const count = 500000;

function mergeSort(a: Int32Array, tmp: Int32Array, lo: number, hi: number): void {
    if (hi - lo < 2) return;
    const mid = lo + ((hi - lo) >>> 1);
    mergeSort(a, tmp, lo, mid);
    mergeSort(a, tmp, mid, hi);
    let i = lo;
    let j = mid;
    let k = lo;
    while (i < mid && j < hi) tmp[k++] = a[i] <= a[j] ? a[i++] : a[j++];
    while (i < mid) tmp[k++] = a[i++];
    while (j < hi) tmp[k++] = a[j++];
    for (k = lo; k < hi; k++) a[k] = tmp[k];
}

function main(): void {
    const a = new Int32Array(count);
    const tmp = new Int32Array(count);
    let seed = 88172645;
    for (let i = 0; i < count; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        a[i] = (seed >>> 0) % 10000000;
    }
    mergeSort(a, tmp, 0, count);
    let sorted = true;
    for (let i = 1; i < count; i++) {
        if (a[i - 1] > a[i]) sorted = false;
    }
    let checksum = 0;
    for (const value of a) checksum = (checksum * 31 + value) % 1000000007;
    console.log(sorted ? "True" : "False");
    console.log(a[0]);
    console.log(a[count / 2]);
    console.log(a[count - 1]);
    console.log(checksum);
}

main();
