function Run(data: Int32Array): bigint {
    let deficit: Int32Array = new Int32Array(4);
    let next: Int32Array = new Int32Array([0, 1, 2, 3]);
    let checksum: bigint = BigInt(0);
    let sequence: number = 0;
    while ((sequence < data.length)) {
        for (let lane: number = 0; (lane < 4); (lane = ((lane + 1) | 0))) {
            (deficit[lane] = ((deficit[lane] + ((3 + lane) | 0)) | 0));
            while ((next[lane] < data.length)) {
                let cost: number = ((1 + (((data[next[lane]] & 15) | 0))) | 0);
                if ((cost > deficit[lane])) {
                    break;
                }
                (deficit[lane] = ((deficit[lane] - cost) | 0));
                (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((sequence = ((sequence + 1) | 0)), (((next[lane] + 1) | 0))) | 0)))));
                (next[lane] = ((next[lane] + 4) | 0));
            }
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 256683;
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
