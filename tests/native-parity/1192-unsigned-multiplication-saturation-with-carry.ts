function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: number = ((x[i] === ((-64) | 0)) ? 0 : ((x[i] === ((-63) | 0)) ? 1 : ((x[i] === 64) ? 4294967295 : (Math.imul(((Math.abs(x[i]) | 0) >>> 0), 131071) >>> 0))));
        let b: number = ((x[((i + 1) | 0)] === ((-64) | 0)) ? 0 : ((x[((i + 1) | 0)] === ((-63) | 0)) ? 1 : ((x[((i + 1) | 0)] === 64) ? 4294967295 : (Math.imul(((Math.abs(x[((i + 1) | 0)]) | 0) >>> 0), 131071) >>> 0))));
        let product: bigint = BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(a)) * BigInt(b)));
        let low: number = (Number(BigInt.asUintN(32, product)) >>> 0);
        let high: number = (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (product >> BigInt(32 & 63)))))) >>> 0);
        let saturated: number = ((high === 0) ? low : 4294967295);
        (hash = Mix(Mix(Mix(hash, ((((saturated & 65535) >>> 0)) | 0)), ((((saturated >>> 16) >>> 0)) | 0)), (high | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([((-64) | 0), 64, 64, 64, 0, 0, ((-63) | 0), 1, 64, ((-63) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490393;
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
