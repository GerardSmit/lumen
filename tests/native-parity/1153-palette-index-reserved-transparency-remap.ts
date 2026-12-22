function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let source: number = ((x[i] & 15) | 0);
        let transparent: number = ((x[((i + 1) | 0)] & 15) | 0);
        let alias: number = ((x[((i + 2) | 0)] & 15) | 0);
        let canonical: number = ((source === transparent) ? 0 : ((source < transparent) ? ((source + 1) | 0) : source));
        let mapped: number = ((canonical === 0) ? 0 : (((((((canonical + alias) | 0)) % 15) | 0) + 1) | 0));
        (hash = Mix(Mix(hash, mapped), ((canonical === 0) ? 1 : 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 12, 9]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 2, 1, 2, 2, 3, 3, 2, 5, 0, 15, 0, 14, 15, 14, 15, 15, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490416;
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
