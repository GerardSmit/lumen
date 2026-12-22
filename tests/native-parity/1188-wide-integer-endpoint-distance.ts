function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: bigint = ((x[i] === ((-64) | 0)) ? -9223372036854775808n : ((x[i] === 64) ? 9223372036854775807n : BigInt.asIntN(64, (72057594037937909n * BigInt(x[i])))));
        let b: bigint = ((x[((i + 1) | 0)] === ((-64) | 0)) ? -9223372036854775808n : ((x[((i + 1) | 0)] === 64) ? 9223372036854775807n : BigInt.asIntN(64, (72057594037937909n * BigInt(x[((i + 1) | 0)])))));
        let distance: bigint = ((a >= b) ? BigInt.asUintN(64, (BigInt.asUintN(64, a) - BigInt.asUintN(64, b))) : BigInt.asUintN(64, (BigInt.asUintN(64, b) - BigInt.asUintN(64, a))));
        (hash = Mix(Mix(hash, (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (distance & BigInt(65535)))))) | 0)), (Number(BigInt.asUintN(32, (BigInt.asUintN(64, ((BigInt.asUintN(64, (distance >> BigInt(16 & 63)))) & BigInt(65535)))))) | 0)));
        (hash = Mix(Mix(hash, (Number(BigInt.asUintN(32, (BigInt.asUintN(64, ((BigInt.asUintN(64, (distance >> BigInt(32 & 63)))) & BigInt(65535)))))) | 0)), (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (distance >> BigInt(48 & 63)))))) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([0, 0, ((-64) | 0), 64, 64, ((-64) | 0), ((-64) | 0), ((-63) | 0), ((-1) | 0), 0, 1, 2, ((-64) | 0), ((-64) | 0), 31, 32]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490389;
    let block: Int32Array = new Int32Array(147);
    for (let length: number = 21; (length <= block.length); (length = ((length + 1) | 0))) {
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            (state = ((state ^ ((state << 13) >>> 0)) >>> 0));
            (state = ((state ^ ((state >>> 17) >>> 0)) >>> 0));
            (state = ((state ^ ((state << 5) >>> 0)) >>> 0));
            (block[i] = (((((((((state >>> 8) >>> 0)) % 129) >>> 0)) | 0) - 64) | 0));
        }
        (checksum = Mix(checksum, (Run(block.subarray(0, (0 + length))) | 0)));
    }
    console.log(String(checksum));
    return;
}

main();
