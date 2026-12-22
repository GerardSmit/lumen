function Run(data: Int32Array): bigint {
    let time: number = 0;
    let pending: number = 0;
    let due: number = ((-1) | 0);
    let delivered: bigint = BigInt(0);
    for (const arrival of data) {
        (time = ((time + ((arrival & 15) | 0)) | 0));
        if (((due >= 0) && (due <= time))) {
            (delivered = BigInt.asIntN(64, (delivered + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(due)) * BigInt(pending))))));
            (pending = 0);
        }
        (pending = ((pending + ((1 + (((arrival >> 4) | 0))) | 0)) | 0));
        (due = ((time + 9) | 0));
    }
    return BigInt.asIntN(64, (delivered + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(due)) * BigInt(pending)))));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 255245;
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
