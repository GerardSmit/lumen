function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let front: number = (Math.abs(x[i]) | 0);
        let back: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let flags: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let first: number = ((((((((((front / 10) | 0)) << 8) | 0)) | ((((((front % 10) | 0)) << 4) | 0))) | 0) | (((flags & 15) | 0))) | 0);
        let second: number = ((((((((((back / 10) | 0)) << 8) | 0)) | ((((((back % 10) | 0)) << 4) | 0))) | 0) | ((((((flags >> 2) | 0)) & 15) | 0))) | 0);
        if ((((((first & 15) | 0)) > 9) || ((((second & 15) | 0)) > 9))) {
            (hash = Mix(hash, ((-1) | 0)));
            continue;
        }
        let carry: number = 0;
        let packed: number = 0;
        for (let shift: number = 0; (shift < 12); (shift = ((shift + 4) | 0))) {
            let value: number = ((((((((((first >> shift) | 0)) & 15) | 0)) + ((((((second >> shift) | 0)) & 15) | 0))) | 0) + carry) | 0);
            (carry = ((value > 9) ? 1 : 0));
            (packed = ((packed | (((((value - (Math.imul(carry, 10) | 0)) | 0)) << shift) | 0)) | 0));
        }
        (hash = Mix(hash, ((packed | (((carry << 12) | 0))) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([49, 1, 7, 64, 64, 5, 0, 0, 10, 0, 0, 0, 12, 8, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490383;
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
