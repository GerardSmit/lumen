function Run(data: Int32Array): bigint {
    let keys: Int32Array = new Int32Array(3);
    let counts: Int32Array = new Int32Array(3);
    for (const value of data) {
        let key: number = (((((value & 7) | 0)) < 3) ? 31 : value);
        let slot: number = keys.indexOf(key);
        if ((slot < 0)) {
            (slot = counts.indexOf(0));
        }
        if ((slot >= 0)) {
            (keys[slot] = key);
            (counts[slot] = ((counts[slot] + 1) | 0));
        }
        else {
            for (let i: number = 0; (i < counts.length); (i = ((i + 1) | 0))) {
                (counts[i] = ((counts[i] - 1) | 0));
            }
        }
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < keys.length); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((Math.imul((((i + 1) | 0)), (((keys[i] + 1) | 0))) | 0), counts[i]) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 266749;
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
