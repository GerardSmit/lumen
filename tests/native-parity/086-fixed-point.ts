const fractionBits = 16n;
const one = 1 << 16;
const pi = 205887;
const twoPi = 411775;

function raw32(value: bigint): number {
    return Number(BigInt.asIntN(32, value));
}

function multiply(a: number, b: number): number {
    return raw32((BigInt(a) * BigInt(b)) >> fractionBits);
}

function divide(a: number, b: number): number {
    return raw32((BigInt(a) << fractionBits) / BigInt(b));
}

function sqrt(raw: number): number {
    let value = BigInt.asUintN(64, BigInt(raw) << fractionBits);
    let result = 0n;
    let bit = 1n << 62n;
    while (bit > value) bit >>= 2n;
    while (bit !== 0n) {
        if (value >= result + bit) {
            value -= result + bit;
            result = (result >> 1n) + bit;
        } else result >>= 1n;
        bit >>= 2n;
    }
    return raw32(result);
}

function sin(x: number): number {
    while (x > pi) x = (x - twoPi) | 0;
    while (x < -pi) x = (x + twoPi) | 0;
    const x2 = multiply(x, x);
    const x3 = multiply(x2, x);
    const x5 = multiply(x3, x2);
    const x7 = multiply(x5, x2);
    return (x - Math.trunc(x3 / 6) + Math.trunc(x5 / 120) - Math.trunc(x7 / 5040)) | 0;
}

function main(): void {
    const points = 1024;
    const px = new Int32Array(points);
    const py = new Int32Array(points);
    let seed = 31337;
    for (let i = 0; i < points; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        px[i] = (seed >>> 12) - (1 << 19);
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        py[i] = (seed >>> 12) - (1 << 19);
    }
    let lengthSum = 0;
    let ratioSum = 0;
    let angle = 0;
    for (let frame = 0; frame < 1000; frame++) {
        angle = (angle + Math.trunc(one / 50)) | 0;
        const s = sin(angle);
        const c = sin((angle + Math.trunc(pi / 2)) | 0);
        for (let i = 0; i < points; i++) {
            const x = (multiply(px[i], c) - multiply(py[i], s)) | 0;
            const y = (multiply(px[i], s) + multiply(py[i], c)) | 0;
            const length = sqrt((multiply(x, x) + multiply(y, y)) | 0);
            lengthSum += length;
            if (length > one) ratioSum += divide(x, length);
            px[i] = x + (y >> 10);
            py[i] = y - (x >> 10);
        }
    }
    let checksum = 0;
    for (let i = 0; i < points; i++) checksum += px[i] * 3 + py[i];
    console.log(lengthSum);
    console.log(ratioSum);
    console.log(checksum);
    console.log(sin(one));
    console.log(angle);
}

main();
