function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let width: Int32Array = new Int32Array(74);
    let positions: Int32Array = new Int32Array(75);
    let count: number = ((n / 2) | 0);
    for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
        (width[i] = (((((x[(Math.imul(2, i) | 0)] & 1) | 0)) !== 0) ? 1 : 2));
    }
    let changed: number = 0;
    do {
        (positions[0] = 0);
        for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
            (positions[((i + 1) | 0)] = ((positions[i] + width[i]) | 0));
        }
        (changed = 0);
        for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
            let target: number = (((Math.abs(x[(((Math.imul(2, i) | 0) + 1) | 0)]) | 0) % (((count + 1) | 0))) | 0);
            let displacement: number = ((positions[target] - positions[((i + 1) | 0)]) | 0);
            if (((width[i] === 1) && (((displacement < ((-3) | 0)) || (displacement > 3))))) {
                (width[i] = 3);
                (changed = 1);
            }
        }
    }
    while ((changed !== 0));
    for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
        if (((((x[(Math.imul(2, i) | 0)] & 1) | 0)) !== 0)) {
            let target: number = (((Math.abs(x[(((Math.imul(2, i) | 0) + 1) | 0)]) | 0) % (((count + 1) | 0))) | 0);
            (hash = Mix(Mix(hash, width[i]), ((positions[target] - positions[((i + 1) | 0)]) | 0)));
        }
    }
    return Mix(hash, positions[count]);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 6, 12, 8]);
    let values: Int32Array = new Int32Array([1, 0, 0, 0, 0, 0, 1, 0, 1, 3, 1, 6, 0, 1, 1, 0, 0, 1, 0, 0, 1, 4, 0, 0, 1, 0, 1, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491064;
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
