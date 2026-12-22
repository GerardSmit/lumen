function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    if ((n === 0)) {
        return hash;
    }
    let live: number = ((x[0] & 15) | 0);
    let count: number = (((((n - 1) | 0)) / 4) | 0);
    for (let instruction: number = ((count - 1) | 0); (instruction >= 0); (instruction = ((instruction - 1) | 0))) {
        let i: number = (((Math.imul(instruction, 4) | 0) + 1) | 0);
        let written: number = ((1 << (((x[i] & 3) | 0))) | 0);
        let first: number = ((1 << (((x[((i + 1) | 0)] & 3) | 0))) | 0);
        let second: number = ((1 << (((x[((i + 2) | 0)] & 3) | 0))) | 0);
        let hasSideEffect: number = ((x[((i + 3) | 0)] & 1) | 0);
        let keep: number = ((((((live & written) | 0)) !== 0) || (hasSideEffect !== 0)) ? 1 : 0);
        if ((keep !== 0)) {
            (live = (((((((live & ((~written) | 0)) | 0)) | first) | 0) | second) | 0));
        }
        (hash = Mix(Mix(hash, keep), live));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 5, 9, 9]);
    let values: Int32Array = new Int32Array([0, 0, 0, 1, 2, 1, 1, 0, 1, 2, 0, 1, 3, 3, 0, 1, 2, 0, 0, 0, 0, 3, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491065;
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
