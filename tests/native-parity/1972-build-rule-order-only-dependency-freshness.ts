function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 9) | 0))) {
        let builtAt: number = x[block];
        let outcome: number = 0;
        let end: number = (Math.min(((block + 9) | 0), n) | 0);
        for (let i: number = ((block + 1) | 0); (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
            let kind: number = ((x[i] & 3) | 0);
            let dependency: number = x[((i + 1) | 0)];
            if (((((kind & 2) | 0)) !== 0)) {
                (outcome = ((outcome | 2) | 0));
            }
            else {
                if ((((((kind & 1) | 0)) === 0) && (dependency > builtAt))) {
                    (outcome = ((outcome | 1) | 0));
                }
            }
        }
        (hash = Mix(hash, outcome));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 3, 3, 5, 7]);
    let values: Int32Array = new Int32Array([0, 0, 1, 64, 0, 0, 64, 0, 0, 0, 2, 0, 0, 0, 3, 2, 5, 1, 10]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490629;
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
