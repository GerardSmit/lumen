function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let columns: Int32Array = new Int32Array(74);
    let rows: Int32Array = new Int32Array(74);
    let count: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let a: number = x[i];
        let b: number = x[((i + 1) | 0)];
        let accepted: number = 1;
        for (let j: number = 0; (j < count); (j = ((j + 1) | 0))) {
            let dx: number = ((a - columns[j]) | 0);
            let dy: number = ((b - rows[j]) | 0);
            if (((((Math.imul(dx, dx) | 0) + (Math.imul(dy, dy) | 0)) | 0) < 25)) {
                (accepted = 0);
                break;
            }
        }
        if ((accepted !== 0)) {
            (columns[count] = a);
            (rows[(count++)] = b);
        }
        (hash = Mix(Mix(hash, accepted), count));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 6, 8, 6]);
    let values: Int32Array = new Int32Array([0, 0, 0, 0, 3, 4, 0, 4, ((-20) | 0), 20, ((-21) | 0), 20, 20, ((-20) | 0), 20, ((-20) | 0), 0, 0, 3, 0, 6, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491053;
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
