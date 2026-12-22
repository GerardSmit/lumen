function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let symbols: Int32Array = new Int32Array(8);
    for (let symbol: number = 0; (symbol < 8); (symbol = ((symbol + 1) | 0))) {
        (symbols[symbol] = symbol);
    }
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let symbol: number = ((x[i] & 7) | 0);
        let index: number = 0;
        while ((symbols[index] !== symbol)) {
            (index = ((index + 1) | 0));
        }
        (hash = Mix(hash, index));
        for (let j: number = index; (j > 0); (j = ((j - 1) | 0))) {
            (symbols[j] = symbols[((j - 1) | 0)]);
        }
        (symbols[0] = symbol);
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 3, 6, 8]);
    let values: Int32Array = new Int32Array([0, 6, 6, 6, 1, 2, 1, 3, 2, 0, 7, 6, 5, 4, 3, 2, 1, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490033;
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
