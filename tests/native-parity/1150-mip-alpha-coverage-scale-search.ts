function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 8) | 0))) {
        let end: number = (Math.min(((block + 8) | 0), n) | 0);
        let target: number = (((Math.abs(x[block]) | 0) % (((end - block) | 0))) | 0);
        let smallest: number = 33;
        let low: number = 0;
        let high: number = 32;
        while ((low <= high)) {
            let scale: number = (((((low + high) | 0)) / 2) | 0);
            let covered: number = 0;
            for (let i: number = ((block + 1) | 0); (i < end); (i = ((i + 1) | 0))) {
                if (((Math.imul((Math.abs(x[i]) | 0), scale) | 0) >= 256)) {
                    (covered = ((covered + 1) | 0));
                }
            }
            if ((covered >= target)) {
                (smallest = scale);
                (high = ((scale - 1) | 0));
            }
            else {
                (low = ((scale + 1) | 0));
            }
        }
        (hash = Mix(hash, smallest));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 2, 2, 2, 8]);
    let values: Int32Array = new Int32Array([0, 1, 8, 1, 0, 1, 32, 2, ((-16) | 0), 32, 8, 2, 7, 0, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490447;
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
