function Run(data: Int32Array): bigint {
    let upward: number = 0;
    let downward: number = 0;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let sample: number = ((data[i] + ((((((i & 127) | 0)) < 64) ? 16 : ((-16) | 0)))) | 0);
        (upward = (Math.max(0, ((((upward + sample) | 0) - 136) | 0)) | 0));
        (downward = (Math.max(0, ((((downward + 120) | 0) - sample) | 0)) | 0));
        if (((upward >= 400) || (downward >= 400))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((upward >= 400) ? upward : (Math.imul(3, downward) | 0)))) | 0)))));
            (upward = (downward = 0));
        }
    }
    return BigInt.asIntN(64, (BigInt.asIntN(64, (checksum + BigInt(upward))) + BigInt.asIntN(64, (3n * BigInt(downward)))));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 268187;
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
