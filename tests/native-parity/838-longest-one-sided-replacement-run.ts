function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let start: number = 0;
    let replacements: number = 0;
    let best: number = 0;
    for (let end: number = 0; (end < n); (end = ((end + 1) | 0))) {
        (replacements = ((replacements + ((x[end] > 0) ? 0 : 1)) | 0));
        while ((replacements > 2)) {
            (replacements = ((replacements - ((x[start] > 0) ? 0 : 1)) | 0));
            (start = ((start + 1) | 0));
        }
        (best = (Math.max(best, ((((end - start) | 0) + 1) | 0)) | 0));
    }
    return Mix(2166136261, best);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 3, 6, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 0, ((-1) | 0), 1, ((-1) | 0), 1, 1, ((-1) | 0), 1, 1, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489719;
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
