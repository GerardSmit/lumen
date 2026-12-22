const size = 1 << 20;
const passes = 8;
const adlerModulus = 65521;

function adler32Simple(data: Uint8Array, length: number): number {
    let a = 1;
    let b = 0;
    for (let i = 0; i < length; i++) {
        a = (a + data[i]) % adlerModulus;
        b = (b + a) % adlerModulus;
    }
    return ((b << 16) | a) >>> 0;
}

function adler32Blocked(data: Uint8Array, length: number): number {
    let a = 1;
    let b = 0;
    let i = 0;
    while (i < length) {
        const end = Math.min(i + 5552, length);
        for (; i < end; i++) {
            a += data[i];
            b += a;
        }
        a %= adlerModulus;
        b %= adlerModulus;
    }
    return ((b << 16) | a) >>> 0;
}

function fletcher16(data: Uint8Array, length: number): number {
    let sum1 = 0;
    let sum2 = 0;
    for (let i = 0; i < length; i++) {
        sum1 = (sum1 + data[i]) % 255;
        sum2 = (sum2 + sum1) % 255;
    }
    return (sum2 << 8) | sum1;
}

function main(): void {
    const data = new Uint8Array(size);
    let seed = 7;
    for (let i = 0; i < size; i++) {
        seed = (Math.imul(seed, 214013) + 2531011) >>> 0;
        data[i] = seed >>> 16;
    }
    let simple = 0;
    let blocked = 0;
    let fletcher = 0;
    let agree = 0;
    for (let pass = 0; pass < passes; pass++) {
        const length = size - pass * 4567;
        simple = adler32Simple(data, length);
        blocked = adler32Blocked(data, length);
        if (simple === blocked) agree++;
        fletcher += fletcher16(data, length >>> 1);
        data[pass * 31] ^= 0x5A;
    }
    console.log(simple);
    console.log(blocked);
    console.log(fletcher);
    console.log(agree);
}

main();
