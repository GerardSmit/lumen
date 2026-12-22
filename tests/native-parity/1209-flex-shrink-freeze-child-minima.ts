function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let minimum: Int32Array = new Int32Array(3);
    let sizes: Int32Array = new Int32Array(3);
    for (let block: number = 0; (((block + 6) | 0) < n); (block = ((block + 7) | 0))) {
        let available: number = (Math.abs(x[block]) | 0);
        let total: number = 0;
        for (let child: number = 0; (child < 3); (child = ((child + 1) | 0))) {
            (minimum[child] = (((Math.abs(x[((((block + 1) | 0) + (Math.imul(2, child) | 0)) | 0)]) | 0) % 10) | 0));
            (sizes[child] = ((minimum[child] + (((Math.abs(x[((((block + 2) | 0) + (Math.imul(2, child) | 0)) | 0)]) | 0) % 20) | 0)) | 0));
            (total = ((total + sizes[child]) | 0));
        }
        while ((total > available)) {
            let changed: number = 0;
            for (let child: number = 0; ((child < 3) && (total > available)); (child = ((child + 1) | 0))) {
                if ((sizes[child] <= minimum[child])) {
                    continue;
                }
                (sizes[child] = ((sizes[child] - 1) | 0));
                (total = ((total - 1) | 0));
                (changed = 1);
            }
            if ((changed === 0)) {
                break;
            }
        }
        for (let child: number = 0; (child < 3); (child = ((child + 1) | 0))) {
            (hash = Mix(hash, sizes[child]));
        }
        (hash = Mix(hash, (Math.max(((total - available) | 0), 0) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 7, 7, 7, 7]);
    let values: Int32Array = new Int32Array([0, 3, 7, 5, 4, 0, 9, 17, 0, 9, 7, 2, 3, 6, 24, 3, 7, 4, 2, 3, 0, 64, 9, 19, 9, 19, 9, 19]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490376;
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
