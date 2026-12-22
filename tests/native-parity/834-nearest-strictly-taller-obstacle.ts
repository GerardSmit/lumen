function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let stack: Int32Array = new Int32Array(147);
    let used: number = 0;
    for (let i: number = ((n - 1) | 0); (i >= 0); (i = ((i - 1) | 0))) {
        while (((used > 0) && (x[stack[((used - 1) | 0)]] <= x[i]))) {
            (used = ((used - 1) | 0));
        }
        if ((used > 0)) {
            let at: number = stack[((used - 1) | 0)];
            (hash = Mix(Mix(hash, ((at - i) | 0)), x[at]));
        }
        else {
            (hash = Mix(hash, ((-1) | 0)));
        }
        (stack[(used++)] = i);
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 5, 4, 3]);
    let values: Int32Array = new Int32Array([3, 3, 4, 4, 3, 4, 5, 2, ((-1) | 0), ((-1) | 0), ((-2) | 0), 0, 7, 6, 5]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489715;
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
