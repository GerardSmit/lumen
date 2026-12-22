function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let memory: Int32Array = new Int32Array(4);
    memory.fill(0);
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let a: number = ((x[i] & 3) | 0);
        let b: number = ((x[((i + 2) | 0)] & 3) | 0);
        let oldA: number = memory[a];
        let oldB: number = memory[b];
        let writtenA: number = (((((x[i] & 4) | 0)) !== 0) ? 1 : 0);
        let writtenB: number = (((((x[((i + 2) | 0)] & 4) | 0)) !== 0) ? 1 : 0);
        if ((writtenA !== 0)) {
            (memory[a] = x[((i + 1) | 0)]);
        }
        if ((writtenB !== 0)) {
            (memory[b] = x[((i + 3) | 0)]);
        }
        (hash = Mix(Mix(Mix(hash, oldA), oldB), ((a === b) ? memory[a] : ((-999) | 0))));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 4, 4]);
    let values: Int32Array = new Int32Array([4, 10, 4, 50, 0, 0, 0, 0, 4, 6, 0, 0, 0, 0, 4, 9, 5, ((-1) | 0), 6, 5, 0, 9, 0, 5]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491008;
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
