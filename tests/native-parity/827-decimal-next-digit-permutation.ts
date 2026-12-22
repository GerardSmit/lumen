function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let digits: Int32Array = new Int32Array(5);
    for (let i: number = 0; (((i + 4) | 0) < n); (i = ((i + 5) | 0))) {
        for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
            (digits[k] = (((Math.abs(x[((i + k) | 0)]) | 0) % 10) | 0));
        }
        let pivot: number = 3;
        while (((pivot >= 0) && (digits[pivot] >= digits[((pivot + 1) | 0)]))) {
            (pivot = ((pivot - 1) | 0));
        }
        if ((pivot < 0)) {
            (hash = Mix(hash, ((-1) | 0)));
            continue;
        }
        let successor: number = 4;
        while ((digits[successor] <= digits[pivot])) {
            (successor = ((successor - 1) | 0));
        }
        let temp: number = digits[pivot];
        (digits[pivot] = digits[successor]);
        (digits[successor] = temp);
        for (let low: number = ((pivot + 1) | 0), high: number = 4; (low < high); (low = ((low + 1) | 0)), (high = ((high - 1) | 0))) {
            (temp = digits[low]);
            (digits[low] = digits[high]);
            (digits[high] = temp);
        }
        for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
            (hash = Mix(hash, digits[k]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 5, 5, 5]);
    let values: Int32Array = new Int32Array([0, 1, 3, 2, 1, 7, 7, 7, 7, 7, 9, 8, 7, 6, 5, 1, 1, 4, 0, 0, 1, 1, 1, 1, 2]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489738;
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
