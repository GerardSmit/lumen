const bitCount = 1 << 22;
const hashes = 7;
const inserts = 300000;
const queries = 1500000;
const multiplier = 2654435761n;

function mix64(x: bigint): bigint {
    x = BigInt.asUintN(64, (x ^ (x >> 33n)) * 0xFF51AFD7ED558CCDn);
    x = BigInt.asUintN(64, (x ^ (x >> 33n)) * 0xC4CEB9FE1A85EC53n);
    return x ^ (x >> 33n);
}

function add(bits: BigUint64Array, key: bigint): void {
    const hash = mix64(key);
    const h1 = Number(hash & 0xFFFFFFFFn);
    const h2 = Number(hash >> 32n) | 1;
    for (let i = 0; i < hashes; i++) {
        const bit = (h1 + i * h2) & (bitCount - 1);
        bits[bit >>> 6] |= 1n << BigInt(bit & 63);
    }
}

function contains(bits: BigUint64Array, key: bigint): boolean {
    const hash = mix64(key);
    const h1 = Number(hash & 0xFFFFFFFFn);
    const h2 = Number(hash >> 32n) | 1;
    for (let i = 0; i < hashes; i++) {
        const bit = (h1 + i * h2) & (bitCount - 1);
        if ((bits[bit >>> 6] & (1n << BigInt(bit & 63))) === 0n) return false;
    }
    return true;
}

function main(): void {
    const bits = new BigUint64Array(bitCount / 64);
    for (let i = 0; i < inserts; i++) add(bits, BigInt(i) * multiplier);
    let present = 0;
    for (let i = 0; i < inserts; i++) {
        if (contains(bits, BigInt(i) * multiplier)) present++;
    }
    let falsePositives = 0;
    for (let i = 0; i < queries; i++) {
        if (contains(bits, BigInt(i + inserts) * multiplier)) falsePositives++;
    }
    let set = 0;
    for (const word of bits) {
        for (let w = word; w !== 0n; w &= w - 1n) set++;
    }
    console.log(present);
    console.log(falsePositives);
    console.log(set);
    console.log(present === inserts ? "True" : "False");
}

main();
