function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let committed: number = 0;
    let pending: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let command: number = ((x[i] & 15) | 0);
        if ((command < 8)) {
            (pending = ((pending ^ ((1 << command) | 0)) | 0));
        }
        else {
            if ((command < 12)) {
                if (((((pending & 128) | 0)) === 0)) {
                    (committed = ((committed ^ pending) | 0));
                    (hash = Mix(Mix(hash, pending), committed));
                }
                else {
                    (hash = Mix(hash, ((-1) | 0)));
                }
                (pending = 0);
            }
            else {
                (pending = 0);
            }
        }
    }
    return Mix(hash, committed);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 5, 4, 5]);
    let values: Int32Array = new Int32Array([1, 2, 1, 8, 2, 8, 7, 4, 8, 3, 8, 5, 4, 12, 8, 1, 1, 7, 7, 8]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489733;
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
