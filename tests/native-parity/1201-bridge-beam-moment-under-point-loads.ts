function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let length: number = ((n + 1) | 0);
    let forwardReaction: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (forwardReaction = ((forwardReaction + (Math.imul(x[i], (((((length - i) | 0) - 1) | 0))) | 0)) | 0));
    }
    let shear: number = forwardReaction;
    let moment: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (moment = ((moment + shear) | 0));
        (shear = ((shear - (Math.imul(x[i], length) | 0)) | 0));
        (hash = Mix(Mix(hash, moment), shear));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 3, 3, 4]);
    let values: Int32Array = new Int32Array([7, 0, 10, 0, 1, 1, 1, ((-5) | 0), 6, 0, ((-3) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490368;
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
