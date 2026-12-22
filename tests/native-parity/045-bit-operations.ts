function popcount32(x: number): number {
    x -= (x >>> 1) & 0x55555555;
    x = (x & 0x33333333) + ((x >>> 2) & 0x33333333);
    x = (x + (x >>> 4)) & 0x0F0F0F0F;
    return Math.imul(x, 0x01010101) >>> 24;
}

function leadingZeros64(x: bigint): number {
    const high = Number(x >> 32n);
    return high === 0 ? 32 + Math.clz32(Number(x)) : Math.clz32(high);
}

function main(): void {
    const multiplier = 0x2545F4914F6CDD1Dn;
    let state = multiplier;
    let ones = 0;
    let leading = 0;
    let trailing = 0;
    let logs = 0;
    let folded = 0n;
    let powers = 0;
    for (let i = 0; i < 6000000; i++) {
        state ^= state >> 12n;
        state = BigInt.asUintN(64, state ^ (state << 25n));
        state ^= state >> 27n;
        const word = BigInt.asUintN(64, state * multiplier);
        const shift = BigInt(i & 63);
        const low = Number(word & 0xFFFFFFFFn);
        ones += popcount32(Number(word >> 32n)) + 2 * popcount32(low);
        leading += leadingZeros64(word >> shift);
        trailing += low === 0 ? 32 : 31 - Math.clz32(low & -low);
        logs += word === 0n ? 0 : 63 - leadingZeros64(word);
        folded ^= BigInt.asUintN(64, (word << shift) | (word >> (64n - shift)));
        const masked = low & 0xFFF;
        if (masked !== 0 && (masked & (masked - 1)) === 0) powers++;
    }
    console.log(ones);
    console.log(leading);
    console.log(trailing);
    console.log(logs);
    console.log(folded.toString());
    console.log(powers);
}

main();
