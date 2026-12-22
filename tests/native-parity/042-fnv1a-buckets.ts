const keys = 1000000;
const keyBytes = 12;
const buckets = 4096;

function fnv1a32(data: Uint8Array): number {
    let hash = 2166136261;
    for (let i = 0; i < data.length; i++) hash = Math.imul(hash ^ data[i], 16777619);
    return hash >>> 0;
}

function fnv1a64(data: Uint8Array): bigint {
    let hash = 14695981039346656037n;
    for (let i = 0; i < data.length; i++) {
        hash = BigInt.asUintN(64, (hash ^ BigInt(data[i])) * 1099511628211n);
    }
    return hash;
}

function makeKey(key: Uint8Array, n: number): void {
    for (let i = 0; i < key.length; i++) {
        key[i] = 97 + n % 26;
        n = Math.trunc(n / 26);
    }
}

function main(): void {
    const buckets32 = new Int32Array(buckets);
    const buckets64 = new Int32Array(buckets);
    const key = new Uint8Array(keyBytes);
    let x32 = 0;
    let x64 = 0n;
    for (let n = 0; n < keys; n++) {
        makeKey(key, n * 7 + 3);
        const h32 = fnv1a32(key);
        const h64 = fnv1a64(key);
        buckets32[h32 & (buckets - 1)]++;
        buckets64[Number((h64 >> 20n) & BigInt(buckets - 1))]++;
        x32 ^= h32;
        x64 = BigInt.asUintN(64, x64 + h64);
    }
    let max32 = 0;
    let max64 = 0;
    let empty = 0;
    for (let i = 0; i < buckets; i++) {
        if (buckets32[i] > max32) max32 = buckets32[i];
        if (buckets64[i] > max64) max64 = buckets64[i];
        if (buckets32[i] === 0) empty++;
    }
    console.log(x32 >>> 0);
    console.log(x64.toString());
    console.log(max32);
    console.log(max64);
    console.log(empty);
}

main();
