function Run(data: Int32Array): bigint {
    let releaseAt: Int32Array = new Int32Array(8);
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < data.length); (tick = ((tick + 1) | 0))) {
        let worker: number = 0;
        for (let candidate: number = 1; (candidate < releaseAt.length); (candidate = ((candidate + 1) | 0))) {
            if ((releaseAt[candidate] < releaseAt[worker])) {
                (worker = candidate);
            }
        }
        let start: number = (Math.max(tick, releaseAt[worker]) | 0);
        (releaseAt[worker] = ((((start + 1) | 0) + (((data[tick] & 31) | 0))) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((worker + 1) | 0)), (((((start - tick) | 0) + 1) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 260997;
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
