function Run(data: Int32Array): bigint {
    let running: number = 0;
    let best: number = -2147483648;
    let start: number = 0;
    let bestLength: number = 0;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let value: number = ((data[i] - 128) | 0);
        if ((running <= 0)) {
            (running = value);
            (start = i);
        }
        else {
            (running = ((running + value) | 0));
        }
        if ((running > best)) {
            (best = running);
            (bestLength = ((((i - start) | 0) + 1) | 0));
        }
    }
    return BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(best)) * BigInt(bestLength)));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 278253;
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
