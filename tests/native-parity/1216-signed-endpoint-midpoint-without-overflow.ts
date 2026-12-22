function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: number = ((x[i] === ((-64) | 0)) ? -2147483648 : ((x[i] === 64) ? 2147483647 : (Math.imul(x[i], 33554431) | 0)));
        let b: number = ((x[((i + 1) | 0)] === ((-64) | 0)) ? -2147483648 : ((x[((i + 1) | 0)] === 64) ? 2147483647 : (Math.imul(x[((i + 1) | 0)], 33554431) | 0)));
        let total: bigint = BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(a)) + BigInt(b)));
        let midpoint: bigint = BigInt.asIntN(64, ((BigInt.asIntN(64, (total - BigInt((BigInt((((total < BigInt(0)) && (BigInt.asIntN(64, (total % BigInt(2))) !== BigInt(0))) ? 1 : 0))))))) / BigInt(2)));
        (hash = Mix(Mix(hash, (Number(BigInt.asUintN(32, midpoint)) | 0)), (((((a ^ b) | 0)) & 1) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([((-64) | 0), 64, 64, 64, ((-64) | 0), ((-64) | 0), ((-1) | 0), 0, 0, 1, 9, 17]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490353;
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
