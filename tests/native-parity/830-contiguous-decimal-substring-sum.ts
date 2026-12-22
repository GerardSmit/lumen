function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let ending: number = 0;
    let total: number = 0;
    let length: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let value: number = x[i];
        if ((value < 0)) {
            (hash = Mix(hash, total));
            (ending = (total = (length = 0)));
            continue;
        }
        (length = ((length + 1) | 0));
        (ending = ((((((Math.imul(10, ending) | 0) + (Math.imul(length, (((value % 10) | 0))) | 0)) | 0)) % 100003) | 0));
        (total = (((((total + ending) | 0)) % 100003) | 0));
    }
    return Mix(hash, total);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 3, 5, 9]);
    let values: Int32Array = new Int32Array([1, 2, 0, 0, 4, ((-3) | 0), 1, 0, 2, ((-1) | 0), 9, 9, 9, 9, 9, 9, 9, 9, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489743;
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
