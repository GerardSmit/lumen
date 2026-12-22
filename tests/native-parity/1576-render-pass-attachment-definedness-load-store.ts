function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let defined: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let operation: number = (((Math.abs(x[i]) | 0) % 3) | 0);
        let clear: number = ((operation === 1) ? 1 : 0);
        let load: number = ((operation === 0) ? 1 : 0);
        let invalid: number = (((load !== 0) && (defined === 0)) ? 1 : 0);
        let definedDuring: number = ((((clear !== 0) || (((load !== 0) && (defined !== 0)))) || ((((x[((i + 1) | 0)] & 1) | 0)) !== 0)) ? 1 : 0);
        (defined = (((((x[((i + 2) | 0)] & 1) | 0)) !== 0) ? definedDuring : 0));
        (hash = Mix(Mix(Mix(hash, invalid), definedDuring), defined));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 12, 6, 9]);
    let values: Int32Array = new Int32Array([0, 0, 1, 1, 0, 1, 0, 0, 0, 0, 0, 1, 2, 1, 0, 0, 0, 1, 1, 0, 1, 2, 0, 1, 0, 0, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491033;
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
