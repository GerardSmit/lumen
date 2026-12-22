function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 5) | 0) < n); (i = ((i + 6) | 0))) {
        let left: [number, number, number] = ([x[i], x[((i + 1) | 0)], x[((i + 2) | 0)]]).cloneValue();
        let right: [number, number, number] = ([x[((i + 3) | 0)], x[((i + 4) | 0)], x[((i + 5) | 0)]]).cloneValue();
        let field: number = ((left.Item1 !== right.Item1) ? 0 : ((left.Item2 !== right.Item2) ? 1 : ((left.Item3 !== right.Item3) ? 2 : ((-1) | 0))));
        (hash = Mix(Mix(hash, field), (Math.sign(left.CompareTo((right).cloneValue())) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 6, 6, 6, 6]);
    let values: Int32Array = new Int32Array([1, 2, ((-3) | 0), 1, 2, 3, 1, ((-1) | 0), 7, 1, 4, ((-8) | 0), 4, 5, 6, 0, 9, 9, 5, 4, 3, 5, 4, 3]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490635;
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
