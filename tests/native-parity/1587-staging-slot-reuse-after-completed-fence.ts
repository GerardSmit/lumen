function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let usedUntil: Int32Array = new Int32Array(3);
    usedUntil.fill(0);
    let completed: number = 0;
    let submitted: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let selected: number = ((-1) | 0);
        if ((x[i] < 0)) {
            (completed = (Math.min(submitted, ((completed - x[i]) | 0)) | 0));
        }
        else {
            for (let slot: number = 0; (slot < 3); (slot = ((slot + 1) | 0))) {
                if ((usedUntil[slot] <= completed)) {
                    (selected = slot);
                    (usedUntil[slot] = (submitted = ((submitted + 1) | 0)));
                    break;
                }
            }
        }
        (hash = Mix(Mix(Mix(hash, selected), completed), submitted));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 4]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, ((-1) | 0), 0, 0, ((-2) | 0), 0, ((-64) | 0), 0, 0, ((-1) | 0), 0, 0, ((-64) | 0), 0, 0, 0, ((-1) | 0), 0, ((-1) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491010;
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
