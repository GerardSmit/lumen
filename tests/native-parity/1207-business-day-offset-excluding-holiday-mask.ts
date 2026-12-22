function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let day: number = x[i];
        let remaining: number = ((x[((i + 1) | 0)] % 17) | 0);
        let holiday: number = (((Math.abs(x[((i + 2) | 0)]) | 0) % 10) | 0);
        while ((remaining !== 0)) {
            let step: number = ((remaining > 0) ? 1 : ((-1) | 0));
            (day = ((day + step) | 0));
            let weekday: number = (((((((day % 7) | 0) + 7) | 0)) % 7) | 0);
            let cycle: number = (((((((day % 10) | 0) + 10) | 0)) % 10) | 0);
            if (((weekday < 5) && (cycle !== holiday))) {
                (remaining = ((remaining - step) | 0));
            }
        }
        (hash = Mix(hash, day));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([0, 0, 0, 4, 1, 7, 7, ((-1) | 0), 4, ((-1) | 0), ((-3) | 0), 2, 0, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490374;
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
