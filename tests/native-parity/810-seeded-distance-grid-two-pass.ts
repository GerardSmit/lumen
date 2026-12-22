function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let height: number = ((n / 5) | 0);
    let pixels: number = (Math.imul(height, 5) | 0);
    let field: Int32Array = new Int32Array(145);
    for (let i: number = 0; (i < pixels); (i = ((i + 1) | 0))) {
        let distance: number = ((x[i] > 0) ? 0 : 999);
        if ((((i % 5) | 0) !== 0)) {
            (distance = (Math.min(distance, ((field[((i - 1) | 0)] + 1) | 0)) | 0));
        }
        if ((i >= 5)) {
            (distance = (Math.min(distance, ((field[((i - 5) | 0)] + 1) | 0)) | 0));
        }
        (field[i] = distance);
    }
    for (let i: number = ((pixels - 1) | 0); (i >= 0); (i = ((i - 1) | 0))) {
        if ((((i % 5) | 0) !== 4)) {
            (field[i] = (Math.min(field[i], ((field[((i + 1) | 0)] + 1) | 0)) | 0));
        }
        if ((((i + 5) | 0) < pixels)) {
            (field[i] = (Math.min(field[i], ((field[((i + 5) | 0)] + 1) | 0)) | 0));
        }
    }
    for (let i: number = 0; (i < pixels); (i = ((i + 1) | 0))) {
        (hash = Mix(hash, field[i]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 10, 11]);
    let values: Int32Array = new Int32Array([((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 10, 10, ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 10]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489755;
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
