function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let left: number = 0;
    let right: number = 0;
    let leftSets: number = 0;
    let rightSets: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let target: number = ((5 + (((((leftSets + rightSets) | 0)) % 2) | 0)) | 0);
        if (((((x[i] & 1) | 0)) === 0)) {
            (left = ((left + 1) | 0));
        }
        else {
            (right = ((right + 1) | 0));
        }
        if (((left >= target) && (left >= ((right + 2) | 0)))) {
            (leftSets = ((leftSets + 1) | 0));
            (left = (right = 0));
        }
        else {
            if (((right >= target) && (right >= ((left + 2) | 0)))) {
                (rightSets = ((rightSets + 1) | 0));
                (left = (right = 0));
            }
        }
        (hash = Mix(Mix(Mix(Mix(hash, left), right), leftSets), rightSets));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 18, 11]);
    let values: Int32Array = new Int32Array([0, 1, 0, 1, 0, 1, 0, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491026;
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
