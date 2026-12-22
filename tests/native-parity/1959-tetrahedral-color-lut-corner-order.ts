function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let axes: Int32Array = new Int32Array(3);
    for (let block: number = 0; (((block + 10) | 0) < n); (block = ((block + 11) | 0))) {
        for (let j: number = 0; (j < 3); (j = ((j + 1) | 0))) {
            (axes[j] = j);
        }
        for (let j: number = 1; (j < 3); (j = ((j + 1) | 0))) {
            let axis: number = axes[j];
            let pos: number = j;
            while (((pos > 0) && ((((x[((block + axes[((pos - 1) | 0)]) | 0)] & 7) | 0)) < (((x[((block + axis) | 0)] & 7) | 0))))) {
                (axes[pos] = axes[((pos - 1) | 0)]);
                (pos = ((pos - 1) | 0));
            }
            (axes[pos] = axis);
        }
        let a: number = ((x[((block + axes[0]) | 0)] & 7) | 0);
        let b: number = ((x[((block + axes[1]) | 0)] & 7) | 0);
        let c: number = ((x[((block + axes[2]) | 0)] & 7) | 0);
        let firstCorner: number = ((1 << axes[0]) | 0);
        let secondCorner: number = ((firstCorner | (((1 << axes[1]) | 0))) | 0);
        let weighted: number = (((((((Math.imul((((8 - a) | 0)), x[((block + 3) | 0)]) | 0) + (Math.imul((((a - b) | 0)), x[((((block + 3) | 0) + firstCorner) | 0)]) | 0)) | 0) + (Math.imul((((b - c) | 0)), x[((((block + 3) | 0) + secondCorner) | 0)]) | 0)) | 0) + (Math.imul(c, x[((block + 10) | 0)]) | 0)) | 0);
        (hash = Mix(hash, ((weighted / 8) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 11, 11, 11]);
    let values: Int32Array = new Int32Array([7, 5, 3, 0, 10, 20, 30, 40, 50, 60, 70, 0, 0, 0, 10, 20, 30, 8, 7, 1, 6, 5, 2, 7, 4, 0, 10, 20, 30, 40, 50, 60, 70]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490646;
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
