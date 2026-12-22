function Run(data: Int32Array): bigint {
    let sums: BigInt64Array = new BigInt64Array(((data.length + 1) | 0));
    let weighted: BigInt64Array = new BigInt64Array(((data.length + 1) | 0));
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (sums[((i + 1) | 0)] = BigInt.asIntN(64, (sums[i] + BigInt(data[i]))));
        (weighted[((i + 1) | 0)] = BigInt.asIntN(64, (weighted[i] + BigInt((Math.imul((((i + 1) | 0)), data[i]) | 0)))));
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < 512); (i = ((i + 1) | 0))) {
        let first: number = ((i + (((data[i] & 63) | 0))) | 0);
        let last: number = ((((first + data[((i + 512) | 0)]) | 0) + 1) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (weighted[last] - weighted[first])) - BigInt.asIntN(64, (BigInt(first) * (BigInt.asIntN(64, (sums[last] - sums[first]))))))))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 271063;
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
