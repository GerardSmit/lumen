function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let day: number = (((Math.abs(x[i]) | 0) % 28) | 0);
        let firstDayOfWeek: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 7) | 0);
        let closed: number = ((x[((i + 2) | 0)] & 127) | 0);
        let observed: number = ((-1) | 0);
        for (let delta: number = 0; ((delta < 28) && (observed < 0)); (delta = ((delta + 1) | 0))) {
            let upper: number = ((day + delta) | 0);
            let lower: number = ((day - delta) | 0);
            if (((upper < 28) && ((((closed & (((1 << ((((((firstDayOfWeek + upper) | 0)) % 7) | 0))) | 0))) | 0)) === 0))) {
                (observed = upper);
            }
            else {
                if (((lower >= 0) && ((((closed & (((1 << ((((((firstDayOfWeek + lower) | 0)) % 7) | 0))) | 0))) | 0)) === 0))) {
                    (observed = lower);
                }
            }
        }
        (hash = Mix(hash, observed));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([5, 0, 32, 0, 0, 1, 27, 0, 63, 10, 3, ((-1) | 0), 12, 3, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491049;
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
