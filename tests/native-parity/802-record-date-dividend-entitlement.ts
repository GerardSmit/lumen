function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let owned: number = 0;
    let pending: number = 0;
    let paid: number = 0;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let action: number = ((x[i] & 3) | 0);
        let amount: number = (Math.abs(x[((i + 1) | 0)]) | 0);
        if ((action === 0)) {
            (owned = ((owned + amount) | 0));
        }
        else {
            if ((action === 1)) {
                (owned = (Math.max(0, ((owned - amount) | 0)) | 0));
            }
            else {
                if ((action === 2)) {
                    (pending = ((pending + (Math.imul(owned, amount) | 0)) | 0));
                }
                else {
                    (paid = ((paid + pending) | 0));
                    (pending = 0);
                }
            }
        }
        (hash = Mix(Mix(Mix(hash, owned), pending), paid));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 10, 10, 6, 6]);
    let values: Int32Array = new Int32Array([0, 4, 2, 7, 1, 4, 3, 0, 3, 0, 0, 6, 2, 2, 2, 3, 0, 2, 3, 8, 1, 8, 2, 12, 3, 0, 2, 4, 0, 4, 3, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489747;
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
