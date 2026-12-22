function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let written: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let a: number = ((x[i] + 16) | 0);
        let b: number = ((x[((i + 1) | 0)] + 16) | 0);
        let c: number = ((x[((i + 2) | 0)] + 16) | 0);
        if ((((((((((a < 0) || (a >= 32)) || (b < 0)) || (b >= 32)) || (c < 0)) || (c >= 32)) || (a === b)) || (a === c)) || (b === c))) {
            continue;
        }
        (hash = Mix(Mix(Mix(hash, a), b), c));
        (written = ((written + 1) | 0));
    }
    return Mix(hash, written);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 2]);
    let values: Int32Array = new Int32Array([((-16) | 0), ((-15) | 0), 15, 0, 1, 0, 1, 2, 2, 0, 16, 2, ((-17) | 0), 0, 1, 5, 4, 3, 3, 5]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489757;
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
