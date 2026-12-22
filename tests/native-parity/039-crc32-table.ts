const size = 1 << 20;
const passes = 24;

function makeTable(): Uint32Array {
    const table = new Uint32Array(256);
    for (let i = 0; i < 256; i++) {
        let c = i;
        for (let k = 0; k < 8; k++) c = (c & 1) !== 0 ? 0xEDB88320 ^ (c >>> 1) : c >>> 1;
        table[i] = c;
    }
    return table;
}

function crc32(table: Uint32Array, data: Uint8Array, length: number): number {
    let crc = 0xFFFFFFFF;
    for (let i = 0; i < length; i++) crc = table[(crc ^ data[i]) & 0xFF] ^ (crc >>> 8);
    return (~crc) >>> 0;
}

function main(): void {
    const table = makeTable();
    const data = new Uint8Array(size);
    let seed = 12345;
    for (let i = 0; i < size; i++) {
        seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
        data[i] = seed >>> 16;
    }
    let combined = 0;
    let last = 0;
    let even = 0;
    for (let pass = 0; pass < passes; pass++) {
        data[(pass * 7919) & (size - 1)] ^= pass + 1;
        last = crc32(table, data, size - pass * 1000);
        combined = ((combined << 3) | (combined >>> 29)) ^ last;
        if ((last & 1) === 0) even++;
    }
    const check = new Uint8Array([49, 50, 51, 52, 53, 54, 55, 56, 57]);
    console.log(crc32(table, check, check.length));
    console.log(last);
    console.log(combined >>> 0);
    console.log(even);
}

main();
