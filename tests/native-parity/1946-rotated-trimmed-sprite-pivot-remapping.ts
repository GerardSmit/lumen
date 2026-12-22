function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 6) | 0) < n); (i = ((i + 7) | 0))) {
        let width: number = (((Math.abs(x[i]) | 0) + 1) | 0);
        let height: number = (((Math.abs(x[((i + 1) | 0)]) | 0) + 1) | 0);
        let pivotX: number = ((x[((i + 2) | 0)] - x[((i + 4) | 0)]) | 0);
        let pivotY: number = ((x[((i + 3) | 0)] - x[((i + 5) | 0)]) | 0);
        if (((((x[((i + 6) | 0)] & 1) | 0)) !== 0)) {
            (hash = Mix(Mix(Mix(Mix(hash, height), width), ((((height - 1) | 0) - pivotY) | 0)), pivotX));
        }
        else {
            (hash = Mix(Mix(Mix(Mix(hash, width), height), pivotX), pivotY));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 7, 7, 7, 7]);
    let values: Int32Array = new Int32Array([4, 6, 2, 1, 1, 1, 1, 4, 6, 2, 1, 1, 1, 0, 4, 2, ((-3) | 0), 8, 2, 9, 1, 0, 0, 9, 5, 9, 5, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490667;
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
