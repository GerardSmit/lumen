function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let stack: Int32Array = new Int32Array(8);
    let total: Int32Array = new Int32Array(4);
    total.fill(0);
    let depth: number = 0;
    let idle: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let duration: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        let command: number = ((x[i] & 7) | 0);
        if ((depth === 0)) {
            (idle = ((idle + duration) | 0));
        }
        else {
            (total[stack[((depth - 1) | 0)]] = ((total[stack[((depth - 1) | 0)]] + duration) | 0));
        }
        if (((command < 4) && (depth < 8))) {
            (stack[(depth++)] = command);
        }
        else {
            if (((command === 4) && (depth > 0))) {
                (depth = ((depth - 1) | 0));
            }
        }
        (hash = Mix(hash, depth));
    }
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (hash = Mix(hash, total[i]));
    }
    return Mix(hash, idle);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 20]);
    let values: Int32Array = new Int32Array([0, 10, 1, 3, 4, 9, 4, 5, 7, 3, 4, 2, 0, 5, 1, 2, 1, 1, 4, 3, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490654;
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
