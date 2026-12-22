function Run(data: Int32Array): bigint {
    let pending: Int32Array = new Int32Array(4);
    let checksum: bigint = BigInt(0);
    let previous: number = 0;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let priority: number = ((data[i] & 3) | 0);
        (pending[priority] = ((pending[priority] + ((1 + (((data[i] >> 5) | 0))) | 0)) | 0));
        let budget: number = 5;
        for (let level: number = 3; ((level >= 0) && (budget > 0)); (level = ((level - 1) | 0))) {
            let steps: number = (Math.min(pending[level], budget) | 0);
            if ((steps === 0)) {
                continue;
            }
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul((Math.imul((((i + 1) | 0)), (((level + 1) | 0))) | 0), steps) | 0) + (Math.abs(((level - previous) | 0)) | 0)) | 0)))));
            (previous = level);
            (pending[level] = ((pending[level] - steps) | 0));
            (budget = ((budget - steps) | 0));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 261716;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
