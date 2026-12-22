function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let torso: number = 0;
    let worldFoot: number = 0;
    let planted: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        (torso = ((torso + x[i]) | 0));
        let contact: number = ((x[((i + 1) | 0)] & 1) | 0);
        let local: number = x[((i + 2) | 0)];
        if (((contact === 0) || (planted === 0))) {
            (worldFoot = ((torso + local) | 0));
        }
        (planted = contact);
        (hash = Mix(Mix(hash, worldFoot), ((worldFoot - torso) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 6]);
    let values: Int32Array = new Int32Array([0, 1, 9, 10, 1, 5, 10, 0, ((-9) | 0), 2, 0, 5, ((-12) | 0), 1, 9, ((-3) | 0), 1, 6, ((-8) | 0), 1, 0, 12, 1, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490061;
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
