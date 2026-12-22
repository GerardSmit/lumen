const size = 4096;
const rounds = 20000;

function rotateLeft(x: number, bits: number): number {
    return (x << bits) | (x >>> (32 - bits));
}

function fmix32(h: number): number {
    h = Math.imul(h ^ (h >>> 16), 0x85EBCA6B);
    h = Math.imul(h ^ (h >>> 13), 0xC2B2AE35);
    return (h ^ (h >>> 16)) >>> 0;
}

function murmur3(data: Uint8Array, length: number, seed: number): number {
    const c1 = 0xCC9E2D51;
    const c2 = 0x1B873593;
    let h = seed;
    const blocks = length >>> 2;
    for (let i = 0; i < blocks; i++) {
        const p = i * 4;
        const word = data[p] | (data[p + 1] << 8) | (data[p + 2] << 16) | (data[p + 3] << 24);
        const k = Math.imul(rotateLeft(Math.imul(word, c1), 15), c2);
        h = Math.imul(rotateLeft(h ^ k, 13), 5) + 0xE6546B64;
    }
    const tail = blocks * 4;
    const remaining = length & 3;
    if (remaining > 0) {
        let word = data[tail];
        if (remaining >= 2) word ^= data[tail + 1] << 8;
        if (remaining === 3) word ^= data[tail + 2] << 16;
        h ^= Math.imul(rotateLeft(Math.imul(word, c1), 15), c2);
    }
    return fmix32(h ^ length);
}

function main(): void {
    const data = new Uint8Array(size);
    for (let i = 0; i < size; i++) data[i] = i * 131 + (i >>> 5);
    let acc = 0;
    let sum = 0;
    let high = 0;
    for (let r = 0; r < rounds; r++) {
        const h = murmur3(data, size - (r & 1023), r);
        acc ^= h;
        sum += h >>> 16;
        if ((h & 0x80000000) !== 0) high++;
    }
    let keys = 0;
    for (let i = 0; i < 4000000; i++) keys += fmix32(i) >>> 28;
    const hello = new Uint8Array([104, 101, 108, 108, 111]);
    console.log(murmur3(hello, hello.length, 0));
    console.log(acc >>> 0);
    console.log(sum);
    console.log(high);
    console.log(keys);
}

main();
