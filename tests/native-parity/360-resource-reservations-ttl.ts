function Run(data: Int32Array): bigint {
    let expirations: Int32Array = new Int32Array(32);
    let active: number = 0;
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < data.length); (tick = ((tick + 1) | 0))) {
        let now: number = ((tick & 31) | 0);
        (active = ((active - expirations[now]) | 0));
        (expirations[now] = 0);
        let request: number = ((1 + (((data[tick] & 15) | 0))) | 0);
        if ((((active + request) | 0) <= 88)) {
            (active = ((active + request) | 0));
            let duration: number = ((1 + (((data[tick] >> 4) | 0))) | 0);
            (expirations[(((((tick + duration) | 0)) & 31) | 0)] = ((expirations[(((((tick + duration) | 0)) & 31) | 0)] + request) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((tick + 1) | 0)), active) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 258840;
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
