function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let balance: number = (Math.imul(10, (Math.abs(x[i]) | 0)) | 0);
        let payment: number = (((Math.abs(x[((i + 1) | 0)]) | 0) + 4) | 0);
        let rate: number = (((Math.abs(x[((i + 2) | 0)]) | 0) % 8) | 0);
        for (let period: number = 0; ((period < 7) && (balance > 0)); (period = ((period + 1) | 0))) {
            let interest: number = ((((((Math.imul(balance, rate) | 0) + 99) | 0)) / 100) | 0);
            let paid: number = (Math.min(payment, ((balance + interest) | 0)) | 0);
            (balance = ((balance + ((interest - paid) | 0)) | 0));
            (hash = Mix(Mix(Mix(hash, interest), paid), balance));
        }
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 9, 6, 3]);
    let values: Int32Array = new Int32Array([1, 16, 1, 1, 6, 0, 9, 3, 7, 0, 9, 8, 2, 20, 7, 30, 40, 7]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489744;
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
