function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let carry: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        if ((((i % 5) | 0) === 0)) {
            (carry = 0);
        }
        let adjusted: number = (((Math.imul(Math.min(Math.max(((x[i] + 32) | 0), 0), 63), 4) | 0) + carry) | 0);
        let displayed: number = ((adjusted >= 128) ? 252 : 0);
        (carry = (((Math.imul((((adjusted - displayed) | 0)), 3) | 0) / 4) | 0));
        (hash = Mix(hash, displayed));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 10]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-11) | 0), ((-40) | 0), 0, 0, 17, ((-20) | 0), 11, ((-4) | 0), 9, 10, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489939;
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
