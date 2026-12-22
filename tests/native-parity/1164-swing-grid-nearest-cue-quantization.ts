function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let tick: number = x[i];
        let swing: number = ((5 + (((x[((i + 1) | 0)] & 3) | 0))) | 0);
        let start: number = ((tick >= 0) ? (Math.imul(((tick / 12) | 0), 12) | 0) : ((-((Math.imul((((((((-tick) | 0) + 11) | 0)) / 12) | 0), 12) | 0))) | 0));
        let next: number = ((start + 12) | 0);
        let middle: number = ((start + swing) | 0);
        let lower: number = ((tick < middle) ? start : middle);
        let upper: number = ((tick < middle) ? middle : next);
        let snap: number = ((((tick - lower) | 0) < ((upper - tick) | 0)) ? lower : upper);
        (hash = Mix(Mix(hash, snap), ((snap === middle) ? 1 : 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([3, 1, 9, 1, ((-3) | 0), 1, ((-9) | 0), 1, ((-12) | 0), 0, 12, 3, 7, 2, ((-64) | 0), 64]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490429;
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
