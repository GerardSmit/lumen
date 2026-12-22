function Run(data: Int32Array): bigint {
    let reservoir: Int32Array = data.slice(0, 23);
    let state: number = 2287;
    for (let i: number = 23; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        let replacement: number = (Number(BigInt.asUintN(32, (BigInt.asUintN(64, ((BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(state)) * BigInt(((((i + 1) | 0)) >>> 0))))) >> BigInt(32 & 63)))))) | 0);
        if ((replacement < reservoir.length)) {
            (reservoir[replacement] = data[i]);
        }
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < reservoir.length); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), reservoir[i]) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 266030;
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
