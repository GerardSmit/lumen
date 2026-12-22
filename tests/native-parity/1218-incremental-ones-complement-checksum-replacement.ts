function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (((block + 5) | 0) < n); (block = ((block + 6) | 0))) {
        let sum: number = 0;
        let index: number = (((Math.abs(x[((block + 4) | 0)]) | 0) & 3) | 0);
        let previous: number = 0;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            let value: number = ((x[((block + i) | 0)] === ((-64) | 0)) ? 65535 : (((((x[((block + i) | 0)] + 63) | 0)) & 127) | 0));
            (sum = ((sum + value) | 0));
            if ((index === i)) {
                (previous = value);
            }
        }
        (sum = (((((sum & 65535) | 0)) + (((sum >> 16) | 0))) | 0));
        let replaced: number = ((x[((block + 5) | 0)] === ((-64) | 0)) ? 65535 : (((((x[((block + 5) | 0)] + 63) | 0)) & 127) | 0));
        let updated: number = ((((sum + (((65535 - previous) | 0))) | 0) + replaced) | 0);
        (updated = (((((updated & 65535) | 0)) + (((updated >> 16) | 0))) | 0));
        (updated = (((((updated & 65535) | 0)) + (((updated >> 16) | 0))) | 0));
        let checksum: number = ((65535 - updated) | 0);
        (hash = Mix(hash, ((checksum === 0) ? 65535 : checksum)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([((-63) | 0), ((-63) | 0), ((-63) | 0), ((-63) | 0), 0, ((-63) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), 2, ((-63) | 0), ((-64) | 0), ((-63) | 0), ((-63) | 0), ((-63) | 0), 0, ((-64) | 0), 4, 2, 4, 0, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490355;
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
