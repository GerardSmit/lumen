function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let stack: Int32Array = new Int32Array(8);
    let depth: number = 0;
    let current: number = 255;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let command: number = ((x[i] & 3) | 0);
        let content: number = ((x[((i + 1) | 0)] & 255) | 0);
        if (((command === 0) && (depth < 8))) {
            (stack[(depth++)] = current);
            (current = ((current & content) | 0));
        }
        else {
            if (((command === 1) && (depth !== 0))) {
                (current = stack[(depth = ((depth - 1) | 0))]);
            }
            else {
                if ((command >= 2)) {
                    (hash = Mix(Mix(hash, ((content & current) | 0)), depth));
                }
            }
        }
    }
    return Mix(hash, current);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 14, 4, 6, 22]);
    let values: Int32Array = new Int32Array([0, 15, 0, 21, 2, 63, 1, 0, 2, 21, 1, 0, 2, 55, 1, 0, 2, ((-1) | 0), 0, 0, 0, ((-1) | 0), 2, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0), 0, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490625;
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
