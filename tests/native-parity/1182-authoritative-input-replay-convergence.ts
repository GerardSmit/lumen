function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (((block + 5) | 0) < n); (block = ((block + 6) | 0))) {
        let predicted: number = x[block];
        for (let step: number = 0; (step < 3); (step = ((step + 1) | 0))) {
            (predicted = Math.min(Math.max(((predicted + x[((((block + 3) | 0) + step) | 0)]) | 0), ((-32) | 0)), 32));
        }
        let ack: number = (((Math.abs(x[((block + 2) | 0)]) | 0) % 4) | 0);
        let corrected: number = x[((block + 1) | 0)];
        for (let step: number = ack; (step < 3); (step = ((step + 1) | 0))) {
            (corrected = Math.min(Math.max(((corrected + x[((((block + 3) | 0) + step) | 0)]) | 0), ((-32) | 0)), 32));
        }
        (hash = Mix(Mix(Mix(hash, ack), corrected), ((corrected - predicted) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([0, 4, 1, 7, ((-4) | 0), 2, 5, 11, 3, 7, ((-9) | 0), 4, 32, ((-30) | 0), 0, 9, ((-9) | 0), 12, 0, 0, 1, 60, 30, ((-15) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490415;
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
