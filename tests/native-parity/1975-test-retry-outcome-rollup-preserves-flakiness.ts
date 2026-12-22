function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let failures: number = 0;
    let ignored: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let state: number = ((x[i] & 3) | 0);
        if ((state === 0)) {
            (failures = ((failures + 1) | 0));
        }
        else {
            if ((state === 1)) {
                (ignored = ((ignored + 1) | 0));
            }
            else {
                let summary: number = ((state === 2) ? ((failures === 0) ? 1 : 2) : ((failures === 0) ? 3 : 4));
                (hash = Mix(Mix(Mix(hash, summary), failures), ignored));
                (failures = (ignored = 0));
            }
        }
    }
    return Mix(Mix(hash, failures), ignored);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 4, 6, 3]);
    let values: Int32Array = new Int32Array([0, 2, 1, 2, 3, 0, 0, 3, 0, 1, 0, 2, 2, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490630;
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
