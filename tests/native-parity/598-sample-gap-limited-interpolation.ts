function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let left: number = ((-1) | 0);
    let i: number = 0;
    while ((i < n)) {
        if ((x[i] !== 0)) {
            (hash = Mix(hash, x[i]));
            (left = (i++));
            continue;
        }
        let right: number = ((i + 1) | 0);
        while (((right < n) && (x[right] === 0))) {
            (right = ((right + 1) | 0));
        }
        for (; (i < right); (i = ((i + 1) | 0))) {
            let value: number = 0;
            if ((((left >= 0) && (right < n)) && (((right - left) | 0) <= 4))) {
                (value = ((((((Math.imul(x[left], (((right - i) | 0))) | 0) + (Math.imul(x[right], (((i - left) | 0))) | 0)) | 0)) / (((right - left) | 0))) | 0));
            }
            (hash = Mix(hash, value));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 5, 3, 6, 3]);
    let values: Int32Array = new Int32Array([0, 1, 0, 10, 0, 0, 0, 30, ((-5) | 0), 0, 4, ((-8) | 0), 0, 0, 0, 0, ((-2) | 0), 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489959;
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
