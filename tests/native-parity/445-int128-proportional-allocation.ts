function run(a: number, b: number): bigint {
    const amount = (BigInt(a) << 17n) + BigInt(b);
    const whole = BigInt(b) + 65537n;
    return amount * BigInt((a & 65535) + 1) / whole;
}

let state = 0x9d034719;
function next(): number {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return state >>> 0;
}

function main(): void {
    let checksum = 0n;
    for (let i = 0; i < 8192; i++) {
        const a = next();
        const b = next();
        checksum = BigInt.asUintN(64, checksum + run(a, b));
    }
    console.log(checksum.toString());
}

main();
