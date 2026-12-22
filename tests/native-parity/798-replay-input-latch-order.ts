function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let held: number = 0;
    let pressed: number = 0;
    let released: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let next: number = ((x[i] & 15) | 0);
        (pressed = ((pressed | ((((~held) | 0) & next) | 0)) | 0));
        (released = ((released | ((held & ((~next) | 0)) | 0)) | 0));
        (held = next);
        if (((((x[i] & 16) | 0)) === 0)) {
            continue;
        }
        (hash = Mix(Mix(Mix(hash, held), pressed), released));
        (pressed = (released = 0));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 3]);
    let values: Int32Array = new Int32Array([1, 2, 18, 16, 16, 0, 1, 1, 0, 16, 15, 0, 31]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489775;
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
