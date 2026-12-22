function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let state: number = 16;
    for (let i: number = ((n - 1) | 0); (i >= 0); (i = ((i - 1) | 0))) {
        let symbol: number = ((x[i] & 3) | 0);
        let frequency: number = ((symbol === 0) ? 3 : ((symbol === 1) ? 1 : 2));
        let start: number = ((symbol === 0) ? 0 : ((symbol === 1) ? 3 : ((symbol === 2) ? 4 : 6)));
        while ((state >= (Math.imul(4, frequency) | 0))) {
            (hash = Mix(hash, ((state & 1) | 0)));
            (state = ((state / 2) | 0));
        }
        (state = (((((Math.imul(8, (((state / frequency) | 0))) | 0) + ((state % frequency) | 0)) | 0) + start) | 0));
    }
    return Mix(hash, state);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 4, 6, 4, 4]);
    let values: Int32Array = new Int32Array([0, 1, 1, 1, 1, 0, 2, 3, 1, 0, 1, 0, 0, 0, 0, ((-1) | 0), ((-2) | 0), ((-3) | 0), ((-4) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491059;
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
