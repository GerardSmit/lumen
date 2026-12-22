function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let predictor: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let bit: number = ((x[i] >= predictor) ? 1 : 0);
        (predictor = Math.min(Math.max(((predictor + (((bit !== 0) ? 7 : ((-7) | 0)))) | 0), ((-42) | 0)), 42));
        (hash = Mix(Mix(hash, bit), predictor));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 10, 3]);
    let values: Int32Array = new Int32Array([0, 7, 14, 21, 70, 70, 70, 70, 70, 70, 70, 70, ((-64) | 0), ((-64) | 0), ((-4) | 0), ((-4) | 0), ((-4) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489952;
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
