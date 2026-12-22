function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let left: number = 0;
    let right: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let first: number = (((Math.abs(x[i]) | 0) % 7) | 0);
        let second: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 7) | 0);
        let side: number = 0;
        if (((left === first) || (left === second))) {
            (left = ((left === first) ? second : first));
            (side = ((-1) | 0));
        }
        else {
            if (((right === first) || (right === second))) {
                (right = ((right === first) ? second : first));
                (side = 1);
            }
        }
        (hash = Mix(Mix(Mix(hash, side), left), right));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 6, 8]);
    let values: Int32Array = new Int32Array([0, 4, 0, 6, 6, 3, 4, 3, 1, 2, 2, 1, 0, 0, 0, 1, 0, 2, 1, 3, 2, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491024;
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
