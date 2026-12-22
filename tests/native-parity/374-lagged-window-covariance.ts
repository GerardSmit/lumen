function Run(data: Int32Array): bigint {
    let covariance: bigint = BigInt(0);
    let sum: bigint = BigInt(0);
    let lagged: bigint = BigInt(0);
    let checksum: bigint = BigInt(0);
    for (let i: number = 3; (i < data.length); (i = ((i + 1) | 0))) {
        (covariance = BigInt.asIntN(64, (covariance + BigInt((Math.imul(data[i], data[((i - 3) | 0)]) | 0)))));
        (sum = BigInt.asIntN(64, (sum + BigInt(data[i]))));
        (lagged = BigInt.asIntN(64, (lagged + BigInt(data[((i - 3) | 0)]))));
        if ((i >= 35)) {
            (covariance = BigInt.asIntN(64, (covariance - BigInt((Math.imul(data[((i - 32) | 0)], data[((i - 35) | 0)]) | 0)))));
            (sum = BigInt.asIntN(64, (sum - BigInt(data[((i - 32) | 0)]))));
            (lagged = BigInt.asIntN(64, (lagged - BigInt(data[((i - 35) | 0)]))));
        }
        if ((i >= 34)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt(32) * covariance)) - BigInt.asIntN(64, (sum * lagged)))))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 268906;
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
