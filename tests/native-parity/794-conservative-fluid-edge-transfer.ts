function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let tanks: Int32Array = new Int32Array(5);
    let flow: Int32Array = new Int32Array(6);
    flow.fill(0);
    for (let i: number = 0; (i < n); (i = ((i + 5) | 0))) {
        for (let tank: number = 0; (tank < 5); (tank = ((tank + 1) | 0))) {
            (tanks[tank] = ((((i + tank) | 0) < n) ? (Math.abs(x[((i + tank) | 0)]) | 0) : 0));
        }
        for (let edge: number = 0; (edge < 4); (edge = ((edge + 1) | 0))) {
            (flow[((edge + 1) | 0)] = (((((tanks[edge] - tanks[((edge + 1) | 0)]) | 0)) / 4) | 0));
        }
        for (let tank: number = 0; (tank < 5); (tank = ((tank + 1) | 0))) {
            (hash = Mix(hash, ((((tanks[tank] + flow[tank]) | 0) - flow[((tank + 1) | 0)]) | 0)));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 5, 5, 3]);
    let values: Int32Array = new Int32Array([32, 12, 4, 0, 24, 12, 12, 12, 12, 12, 4, 8, ((-20) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489771;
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
