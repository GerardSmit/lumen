function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let armed: number = 0;
    let age: number = 0;
    let anchorX: number = 0;
    let anchorY: number = 0;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        (age = ((age + (((Math.abs(x[i]) | 0) & 15) | 0)) | 0));
        let col: number = x[((i + 1) | 0)];
        let row: number = x[((i + 2) | 0)];
        let dx: number = ((col - anchorX) | 0);
        let dy: number = ((row - anchorY) | 0);
        let hit: number = ((((armed !== 0) && (age <= 6)) && ((((Math.imul(dx, dx) | 0) + (Math.imul(dy, dy) | 0)) | 0) <= 25)) ? 1 : 0);
        if ((hit !== 0)) {
            (armed = 0);
        }
        else {
            (armed = 1);
            (age = 0);
            (anchorX = col);
            (anchorY = row);
        }
        (hash = Mix(Mix(hash, hit), armed));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 9, 6]);
    let values: Int32Array = new Int32Array([0, 0, 0, 6, 3, 4, 0, 3, 4, 1, 0, 0, 2, 0, 6, 6, 0, 6, 1, ((-4) | 0), ((-4) | 0), 7, ((-4) | 0), ((-4) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491039;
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
