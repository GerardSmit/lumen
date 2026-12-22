function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let price: Int32Array = new Int32Array(74);
    let size: Int32Array = new Int32Array(74);
    let active: number = ((n > 0) ? (((((n - 1) | 0)) / 2) | 0) : 0);
    let need: number = ((n > 0) ? (Math.abs(x[0]) | 0) : 0);
    for (let i: number = 0; (i < active); (i = ((i + 1) | 0))) {
        (price[i] = (Math.abs(x[(((Math.imul(2, i) | 0) + 1) | 0)]) | 0));
        (size[i] = (Math.abs(x[(((Math.imul(2, i) | 0) + 2) | 0)]) | 0));
    }
    while ((need !== 0)) {
        let best: number = ((-1) | 0);
        for (let i: number = 0; (i < active); (i = ((i + 1) | 0))) {
            if ((((size[i] !== 0) && (price[i] <= 23)) && (((best < 0) || (price[i] < price[best]))))) {
                (best = i);
            }
        }
        if ((best < 0)) {
            break;
        }
        let quantity: number = (Math.min(need, size[best]) | 0);
        (need = ((need - quantity) | 0));
        (size[best] = ((size[best] - quantity) | 0));
        (hash = Mix(Mix(Mix(hash, best), price[best]), quantity));
    }
    return Mix(hash, need);
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 7, 9, 3]);
    let values: Int32Array = new Int32Array([10, 7, 10, 5, 10, 5, 25, 19, 15, 26, 10, 23, 3, 19, 4, 23, 9, 0, 9, 10]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489748;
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
