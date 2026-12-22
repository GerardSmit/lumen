function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let w: number = (((Math.abs(x[i]) | 0) + 3) | 0);
        let h: number = (((Math.abs(x[((i + 1) | 0)]) | 0) + 3) | 0);
        let contentWidth: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let contentHeight: number = (Math.abs(x[((i + 3) | 0)]) | 0);
        let horizontal: number = 0;
        let vertical: number = 0;
        for (let pass: number = 0; (pass < 3); (pass = ((pass + 1) | 0))) {
            (horizontal = ((contentWidth > ((w - (Math.imul(3, vertical) | 0)) | 0)) ? 1 : 0));
            (vertical = ((contentHeight > ((h - (Math.imul(3, horizontal) | 0)) | 0)) ? 1 : 0));
        }
        (hash = Mix(Mix(Mix(hash, ((horizontal + (Math.imul(2, vertical) | 0)) | 0)), ((w - (Math.imul(3, vertical) | 0)) | 0)), ((h - (Math.imul(3, horizontal) | 0)) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([7, 7, 9, 11, 7, 7, 11, 9, 7, 7, 10, 10, 0, 0, 1, 7, 0, 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490405;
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
