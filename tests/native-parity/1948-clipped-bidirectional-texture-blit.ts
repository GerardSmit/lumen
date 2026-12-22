function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let dest: Int32Array = new Int32Array(5);
    for (let i: number = 0; (((i + 8) | 0) < n); (i = ((i + 9) | 0))) {
        for (let j: number = 0; (j < 5); (j = ((j + 1) | 0))) {
            (dest[j] = ((-999) | 0));
        }
        let from: number = ((x[i] % 7) | 0);
        let to: number = ((x[((i + 1) | 0)] % 7) | 0);
        let width: number = (((Math.abs(x[((i + 2) | 0)]) | 0) % 8) | 0);
        let reverse: number = (((((x[((i + 3) | 0)] & 1) | 0)) !== 0) ? ((-1) | 0) : 1);
        let start: number = (Math.max(0, ((-to) | 0)) | 0);
        let end: number = (Math.min(width, ((5 - to) | 0)) | 0);
        for (let step: number = start; (step < end); (step = ((step + 1) | 0))) {
            let index: number = ((from + (Math.imul(step, reverse) | 0)) | 0);
            if (((index >= 0) && (index < 5))) {
                (dest[((to + step) | 0)] = x[((((i + 4) | 0) + index) | 0)]);
            }
        }
        for (let j: number = 0; (j < 5); (j = ((j + 1) | 0))) {
            (hash = Mix(hash, dest[j]));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 9, 9]);
    let values: Int32Array = new Int32Array([1, ((-1) | 0), 5, 0, 1, 2, 3, 4, 5, 4, ((-1) | 0), 5, 1, 1, 2, 3, 4, 5, ((-3) | 0), 0, 7, 0, 9, 8, 7, 6, 5, 2, 5, 3, 0, 8, 7, 6, 5, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490669;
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
