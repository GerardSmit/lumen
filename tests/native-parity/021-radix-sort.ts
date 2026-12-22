const count = 2000000;

function radixSort(a: Uint32Array, buffer: Uint32Array): void {
    let src = a;
    let dst = buffer;
    for (let shift = 0; shift < 32; shift += 8) {
        const offsets = new Int32Array(257);
        for (const value of src) offsets[((value >>> shift) & 0xFF) + 1]++;
        for (let b = 0; b < 256; b++) offsets[b + 1] += offsets[b];
        for (const value of src) dst[offsets[(value >>> shift) & 0xFF]++] = value;
        const next = src;
        src = dst;
        dst = next;
    }
}

function main(): void {
    const a = new Uint32Array(count);
    const buffer = new Uint32Array(count);
    let seed = 2463534242;
    for (let i = 0; i < a.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        a[i] = seed;
    }
    radixSort(a, buffer);
    let sorted = true;
    for (let i = 1; i < a.length; i++) {
        if (a[i - 1] > a[i]) sorted = false;
    }
    let checksum = 0n;
    for (let i = 0; i < a.length; i += 3) {
        checksum = BigInt.asIntN(64, checksum * 1099511628211n + BigInt(a[i]));
    }
    console.log(sorted ? "True" : "False");
    console.log(a[0]);
    console.log(a[count / 2]);
    console.log(a[count - 1]);
    console.log(checksum.toString());
}

main();
