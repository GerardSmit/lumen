function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let snow: number = 0;
    let runoff: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let temperature: number = x[i];
        let precipitation: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        if ((temperature < 0)) {
            (snow = ((snow + precipitation) | 0));
        }
        else {
            let melt: number = (Math.min(snow, (Math.imul(2, temperature) | 0)) | 0);
            (snow = ((snow - melt) | 0));
            (runoff = ((runoff + ((precipitation + melt) | 0)) | 0));
        }
        (hash = Mix(Mix(hash, snow), runoff));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 4, 2, 2]);
    let values: Int32Array = new Int32Array([((-3) | 0), 12, 0, 9, 2, 0, 3, 4, ((-3) | 0), 5, 10, 5, ((-5) | 0), 0, 64, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490398;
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
