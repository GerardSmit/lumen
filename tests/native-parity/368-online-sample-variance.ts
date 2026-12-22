function roundAway(n: number): number {
    return n < 0 ? -Math.round(-n) : Math.round(n);
}

function Run(data: Int32Array): bigint {
    let mean: number = 0;
    let m2: number = 0;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let sample: number = ((data[i] + 1000000) | 0);
        let delta: number = (sample - mean);
        (mean = (mean + (delta / (((i + 1) | 0)))));
        (m2 = (m2 + (delta * ((sample - mean)))));
        if (((((i & 31) | 0)) === 31)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, BigInt(Math.trunc(roundAway(((m2 / i) * 4))))))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 264592;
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
