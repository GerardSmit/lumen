function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let phase: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let length: number = (((Math.abs(x[i]) | 0) % 18) | 0);
        let at: number = 0;
        while ((at < length)) {
            let painting: number = ((phase < 4) ? 1 : 0);
            let run: number = (Math.min(((length - at) | 0), (((((painting !== 0) ? 4 : 7)) - phase) | 0)) | 0);
            if ((painting !== 0)) {
                (hash = Mix(Mix(hash, at), run));
            }
            (phase = (((((phase + run) | 0)) % 7) | 0));
            (at = ((at + run) | 0));
        }
        (hash = Mix(hash, phase));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 4, 4]);
    let values: Int32Array = new Int32Array([2, 2, 2, 4, 3, 1, 0, 13, 0, 8, 15, 1, ((-1) | 0), 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490641;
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
