function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let severity: Int32Array = new Int32Array(4);
    let message: Int32Array = new Int32Array(4);
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (severity[i] = ((-1) | 0));
    }
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let key: number = ((x[i] & 3) | 0);
        let level: number = ((x[((i + 1) | 0)] & 3) | 0);
        if ((level > severity[key])) {
            (severity[key] = level);
            (message[key] = x[((i + 2) | 0)]);
        }
    }
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        if ((severity[i] >= 0)) {
            (hash = Mix(Mix(Mix(hash, i), severity[i]), message[i]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 9, 9]);
    let values: Int32Array = new Int32Array([0, 0, 8, 0, 0, 9, 0, 1, 5, 0, 2, 4, 0, 1, 3, 3, 0, ((-1) | 0), 0, 0, 9, 3, 1, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490631;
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
