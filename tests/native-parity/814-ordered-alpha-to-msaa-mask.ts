function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let opacity: number = Math.min(Math.max(((x[i] + 32) | 0), 0), 64);
        let samples: number = (((((opacity + 8) | 0)) / 16) | 0);
        let mask: number = 0;
        for (let bit: number = 0; (bit < samples); (bit = ((bit + 1) | 0))) {
            (mask = ((mask | ((1 << ((((((i + (Math.imul(3, bit) | 0)) | 0)) & 3) | 0))) | 0)) | 0));
        }
        (hash = Mix(hash, mask));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 15, 5]);
    let values: Int32Array = new Int32Array([((-40) | 0), ((-32) | 0), ((-25) | 0), ((-24) | 0), ((-23) | 0), ((-9) | 0), ((-8) | 0), ((-7) | 0), 7, 8, 9, 23, 24, 31, 32, 0, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489759;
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
