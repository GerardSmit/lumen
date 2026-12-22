function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (((block + 7) | 0) < n); (block = ((block + 8) | 0))) {
        for (let length: number = 0; (length < 7); (length = ((length + 1) | 0))) {
            let optimum: number = 999;
            let split: number = ((-1) | 0);
            for (let left: number = (Math.max(0, ((length - 3) | 0)) | 0); (left <= (Math.min(3, length) | 0)); (left = ((left + 1) | 0))) {
                let a: number = x[((block + left) | 0)];
                let b: number = x[((((((block + 4) | 0) + length) | 0) - left) | 0)];
                if (((a <= ((-60) | 0)) || (b <= ((-60) | 0)))) {
                    continue;
                }
                if ((((a + b) | 0) < optimum)) {
                    (optimum = ((a + b) | 0));
                    (split = left);
                }
            }
            (hash = Mix(Mix(hash, split), ((split < 0) ? 0 : optimum)));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 8, 8]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, ((-60) | 0), ((-64) | 0), 10, 5, 8, 7, ((-60) | 0), 9, 1, 6, 6, ((-2) | 0), 7, ((-1) | 0), 3, ((-4) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489714;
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
