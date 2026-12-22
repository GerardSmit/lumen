interface SipState {
    v0: bigint;
    v1: bigint;
    v2: bigint;
    v3: bigint;
}

function rotateLeft(x: bigint, bits: bigint): bigint {
    return BigInt.asUintN(64, (x << bits) | (x >> (64n - bits)));
}

function sipRound(s: SipState): void {
    s.v0 = BigInt.asUintN(64, s.v0 + s.v1);
    s.v1 = rotateLeft(s.v1, 13n) ^ s.v0;
    s.v0 = rotateLeft(s.v0, 32n);
    s.v2 = BigInt.asUintN(64, s.v2 + s.v3);
    s.v3 = rotateLeft(s.v3, 16n) ^ s.v2;
    s.v0 = BigInt.asUintN(64, s.v0 + s.v3);
    s.v3 = rotateLeft(s.v3, 21n) ^ s.v0;
    s.v2 = BigInt.asUintN(64, s.v2 + s.v1);
    s.v1 = rotateLeft(s.v1, 17n) ^ s.v2;
    s.v2 = rotateLeft(s.v2, 32n);
}

function sipHash24(k0: bigint, k1: bigint, message: bigint): bigint {
    const s: SipState = {
        v0: k0 ^ 0x736F6D6570736575n,
        v1: k1 ^ 0x646F72616E646F6Dn,
        v2: k0 ^ 0x6C7967656E657261n,
        v3: k1 ^ 0x7465646279746573n,
    };
    const block = 8n << 56n;
    s.v3 ^= message;
    sipRound(s);
    sipRound(s);
    s.v0 ^= message;
    s.v3 ^= block;
    sipRound(s);
    sipRound(s);
    s.v0 ^= block;
    s.v2 ^= 0xFFn;
    sipRound(s);
    sipRound(s);
    sipRound(s);
    sipRound(s);
    return s.v0 ^ s.v1 ^ s.v2 ^ s.v3;
}

function main(): void {
    const k0 = 0x0706050403020100n;
    const k1 = 0x0F0E0D0C0B0A0908n;
    let acc = 0n;
    let chain = 0n;
    let lowBits = 0;
    for (let i = 0; i < 1800000; i++) {
        const hash = sipHash24(k0, k1, BigInt(i));
        acc = BigInt.asUintN(64, acc + hash);
        chain = sipHash24(k0, k1, chain ^ hash);
        if ((hash & 0xFFn) < 16n) lowBits++;
    }
    console.log(sipHash24(k0, k1, 0x0706050403020100n).toString());
    console.log(acc.toString());
    console.log(chain.toString());
    console.log(lowBits);
}

main();
