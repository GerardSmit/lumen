function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let background: Int32Array = new Int32Array(5);
    background.fill(0);
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let pixel: number = ((i % 5) | 0);
        let delta: number = ((x[i] - background[pixel]) | 0);
        let moving: number = (((Math.abs(delta) | 0) >= 18) ? 1 : 0);
        if ((moving === 0)) {
            (background[pixel] = ((background[pixel] + ((delta / 2) | 0)) | 0));
        }
        (hash = Mix(Mix(hash, moving), background[pixel]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 15, 20]);
    let values: Int32Array = new Int32Array([17, 18, ((-17) | 0), ((-18) | 0), 0, 30, 30, ((-28) | 0), ((-28) | 0), 3, 14, 6, ((-13) | 0), 2, ((-4) | 0), 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489938;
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
