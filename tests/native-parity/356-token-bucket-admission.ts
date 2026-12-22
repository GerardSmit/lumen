function Run(data: Int32Array): bigint {
    let tokens: number = 47;
    let accepted: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let request: number = data[i];
        (tokens = (Math.min(47, ((tokens + (Math.imul(2, (((request & 7) | 0))) | 0)) | 0)) | 0));
        let cost: number = ((1 + (((request >> 3) | 0))) | 0);
        if ((cost <= tokens)) {
            (tokens = ((tokens - cost) | 0));
            (accepted = BigInt.asIntN(64, (accepted + BigInt((Math.imul((((i + 1) | 0)), cost) | 0)))));
        }
    }
    return BigInt.asIntN(64, (accepted + BigInt(tokens)));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 255964;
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
