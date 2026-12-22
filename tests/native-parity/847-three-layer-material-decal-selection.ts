function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let baseOpacity: number = Math.min(Math.max(x[i], 0), 60);
        let topOpacity: number = Math.min(Math.max(x[((i + 1) | 0)], 0), 60);
        let eraser: number = Math.min(Math.max(x[((i + 2) | 0)], 0), 60);
        let overlayEnabled: number = ((x[((i + 3) | 0)] > 0) ? 1 : 0);
        let remaining: number = (Math.max(0, ((topOpacity - eraser) | 0)) | 0);
        let useTop: number = (((remaining > 0) && (overlayEnabled !== 0)) ? 1 : 0);
        let visible: number = ((useTop !== 0) ? remaining : baseOpacity);
        (hash = Mix(Mix(hash, ((visible === 0) ? ((-1) | 0) : useTop)), visible));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 12, 8, 4]);
    let values: Int32Array = new Int32Array([40, 50, 45, 1, 40, 45, 50, 1, 0, 40, 1, 0, 0, 0, 20, 0, 0, 60, 0, 1, ((-1) | 0), 9, 0, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489726;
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
