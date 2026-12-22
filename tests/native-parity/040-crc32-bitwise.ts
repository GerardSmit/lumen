const size = 1 << 18;
const passes = 12;

function crc32Bitwise(data: Uint8Array, length: number): number {
    let crc = 0xFFFFFFFF;
    for (let i = 0; i < length; i++) {
        crc ^= data[i];
        for (let k = 0; k < 8; k++) crc = (crc & 1) !== 0 ? (crc >>> 1) ^ 0xEDB88320 : crc >>> 1;
    }
    return (~crc) >>> 0;
}

function crc32cBitwise(data: Uint8Array, length: number): number {
    let crc = 0xFFFFFFFF;
    for (let i = 0; i < length; i++) {
        crc ^= data[i];
        for (let k = 0; k < 8; k++) crc = (crc >>> 1) ^ (0x82F63B78 & -(crc & 1));
    }
    return (~crc) >>> 0;
}

function main(): void {
    const data = new Uint8Array(size);
    let seed = 0x9E3779B97F4A7C15n;
    for (let i = 0; i < size; i++) {
        seed = BigInt.asUintN(64, seed ^ (seed << 13n));
        seed ^= seed >> 7n;
        seed = BigInt.asUintN(64, seed ^ (seed << 17n));
        data[i] = Number(seed & 255n);
    }
    let crc = 0;
    let crcc = 0;
    let total = 0;
    for (let pass = 0; pass < passes; pass++) {
        data[pass * 4099]++;
        crc = crc32Bitwise(data, size - pass * 333);
        crcc = crc32cBitwise(data, size - pass * 777);
        total += crc % 1000 + crcc % 1000;
    }
    const check = new Uint8Array([49, 50, 51, 52, 53, 54, 55, 56, 57]);
    console.log(crc32Bitwise(check, check.length));
    console.log(crc32cBitwise(check, check.length));
    console.log(crc);
    console.log(crcc);
    console.log(total);
}

main();
