function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    if ((n < 3)) {
        return hash;
    }
    let centroid: Int32Array = new Int32Array(3);
    centroid.set(x.subarray(0, 3));
    let sum: Int32Array = new Int32Array(3);
    let count: Int32Array = new Int32Array(3);
    for (let iteration: number = 0; (iteration < 3); (iteration = ((iteration + 1) | 0))) {
        for (let c: number = 0; (c < 3); (c = ((c + 1) | 0))) {
            (sum[c] = (count[c] = 0));
        }
        for (let i: number = 3; (i < n); (i = ((i + 1) | 0))) {
            let k: number = 0;
            for (let c: number = 1; (c < 3); (c = ((c + 1) | 0))) {
                if (((Math.abs(((x[i] - centroid[c]) | 0)) | 0) < (Math.abs(((x[i] - centroid[k]) | 0)) | 0))) {
                    (k = c);
                }
            }
            (sum[k] = ((sum[k] + x[i]) | 0));
            (count[k] = ((count[k] + 1) | 0));
        }
        for (let c: number = 0; (c < 3); (c = ((c + 1) | 0))) {
            if ((count[c] !== 0)) {
                (centroid[c] = ((sum[c] / count[c]) | 0));
            }
            (hash = Mix(Mix(hash, centroid[c]), count[c]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 10, 6, 6]);
    let values: Int32Array = new Int32Array([0, 4, 7, ((-10) | 0), 1, 20, ((-8) | 0), ((-4) | 0), 0, 0, 10, 7, 2, ((-12) | 0), ((-12) | 0), 18, ((-2) | 0), ((-1) | 0), 18, 0, 20, 20, 10, 10, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490048;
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
