const count = 400000;

function siftDown(a: Int32Array, root: number, n: number): void {
    const value = a[root];
    for (;;) {
        let child = 2 * root + 1;
        if (child >= n) break;
        if (child + 1 < n && a[child + 1] > a[child]) child++;
        if (a[child] <= value) break;
        a[root] = a[child];
        root = child;
    }
    a[root] = value;
}

function heapSort(a: Int32Array): void {
    for (let i = (a.length >>> 1) - 1; i >= 0; i--) siftDown(a, i, a.length);
    for (let end = a.length - 1; end > 0; end--) {
        const value = a[0];
        a[0] = a[end];
        a[end] = value;
        siftDown(a, 0, end);
    }
}

function main(): void {
    const a = new Int32Array(count);
    let seed = 1;
    for (let i = 0; i < a.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        a[i] = seed >>> 4;
    }
    heapSort(a);
    let sorted = true;
    for (let i = 1; i < a.length; i++) {
        if (a[i - 1] > a[i]) sorted = false;
    }
    let checksum = 0;
    for (let i = 0; i < a.length; i += 7) checksum += a[i] * (i % 13 + 1);
    console.log(sorted ? "True" : "False");
    console.log(a[0]);
    console.log(a[Math.trunc(count / 3)]);
    console.log(a[count - 1]);
    console.log(checksum);
}

main();
