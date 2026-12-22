function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let units: number = 100;
    let assets: number = 1000;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        (assets = (Math.max(1, ((assets + x[i]) | 0)) | 0));
        let flow: number = Math.min(Math.max(x[((i + 1) | 0)], ((1 - assets) | 0)), 64);
        let change: number = (((Math.imul(flow, units) | 0) / assets) | 0);
        (assets = ((assets + flow) | 0));
        (units = Math.min(Math.max(((units + change) | 0), 1), 1000000));
        (hash = Mix(Mix(Mix(hash, units), assets), (((Math.imul(1000, assets) | 0) / units) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 42, 60]);
    let values: Int32Array = new Int32Array([0, 50, 50, 0, ((-64) | 0), 25, 64, ((-32) | 0), 50, 64, 6, ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63, ((-64) | 0), 63]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491042;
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
