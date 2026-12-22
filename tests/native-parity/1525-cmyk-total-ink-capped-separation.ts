function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let c: number = (Math.abs(x[i]) | 0);
        let m: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let y: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let k: number = (Math.abs(x[((i + 3) | 0)]) | 0);
        let remaining: number = (Math.max(0, ((100 - k) | 0)) | 0);
        let color: number = ((((c + m) | 0) + y) | 0);
        if ((color > remaining)) {
            (c = (((Math.imul(c, remaining) | 0) / color) | 0));
            (m = (((Math.imul(m, remaining) | 0) / color) | 0));
            (y = (((Math.imul(y, remaining) | 0) / color) | 0));
        }
        (hash = Mix(Mix(Mix(Mix(hash, c), m), y), k));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([1, 1, 1, 64, 64, 64, 0, 64, 64, 64, 64, 0, 0, 0, 0, 64, 64, 64, 64, 111]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490052;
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
