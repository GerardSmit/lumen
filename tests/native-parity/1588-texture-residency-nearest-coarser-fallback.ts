function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let resident: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let op: number = ((x[i] & 3) | 0);
        let wanted: number = (((Math.abs(x[((i + 1) | 0)]) | 0) & 7) | 0);
        let bit: number = ((1 << wanted) | 0);
        if ((op === 0)) {
            (resident = ((resident | bit) | 0));
        }
        else {
            if ((op === 1)) {
                (resident = ((resident & ((~bit) | 0)) | 0));
            }
            else {
                let result: number = ((-1) | 0);
                for (let level: number = wanted; (level < 8); (level = ((level + 1) | 0))) {
                    if (((((resident & (((1 << level) | 0))) | 0)) !== 0)) {
                        (result = level);
                        break;
                    }
                }
                (hash = Mix(Mix(hash, result), resident));
            }
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 14, 4, 4, 8]);
    let values: Int32Array = new Int32Array([2, 0, 0, 1, 2, 2, 0, 5, 2, 2, 1, 5, 2, 2, 0, 3, 2, 3, 0, 0, 2, 7, 0, 7, 2, 7, 1, 7, 3, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491013;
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
