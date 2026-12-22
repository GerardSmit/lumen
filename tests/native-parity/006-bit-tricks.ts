function popcount(x: number): number {
    let n = 0;
    while (x !== 0) {
        x &= x - 1;
        n++;
    }
    return n;
}

function reverseBits(x: number): number {
    x = ((x >>> 1) & 0x55555555) | ((x & 0x55555555) << 1);
    x = ((x >>> 2) & 0x33333333) | ((x & 0x33333333) << 2);
    x = ((x >>> 4) & 0x0F0F0F0F) | ((x & 0x0F0F0F0F) << 4);
    x = ((x >>> 8) & 0x00FF00FF) | ((x & 0x00FF00FF) << 8);
    return (x >>> 16) | (x << 16);
}

function leadingZeros(x: number): number {
    let n = 32;
    while (x !== 0) {
        x >>>= 1;
        n--;
    }
    return n;
}

function xorshift(x: bigint): bigint {
    x = BigInt.asUintN(64, x ^ (x << 13n));
    x ^= x >> 7n;
    return BigInt.asUintN(64, x ^ (x << 17n));
}

function main(): void {
    let state = 88172645463325252n;
    let bits = 0;
    let mixed = 0;
    let zeros = 0;
    let oddParity = 0;
    for (let i = 0; i < 2000000; i++) {
        state = xorshift(state);
        const word = Number((state >> 17n) & 0xFFFFFFFFn);
        const ones = popcount(word);
        bits += ones;
        oddParity += ones & 1;
        mixed ^= reverseBits(word) + i;
        mixed = (mixed << 5) | (mixed >>> 27);
        zeros += leadingZeros(word >>> (i & 15));
    }
    console.log(bits);
    console.log(mixed >>> 0);
    console.log(zeros);
    console.log(oddParity);
    console.log(state.toString());
}

main();
