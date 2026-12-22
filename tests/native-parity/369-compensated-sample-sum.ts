function Run(data: Int32Array): bigint {
    let sum: number = 0;
    let correction: number = 0;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let sample: number = ((i === 0) ? 1000000000000000 : ((i === ((data.length - 1) | 0)) ? (-1000000000000000) : ((((data[i] - 96) | 0)) * ((1 / 256)))));
        let adjusted: number = (sample - correction);
        let next: number = (sum + adjusted);
        (correction = (((next - sum)) - adjusted));
        (sum = next);
    }
    return BigInt.asIntN(64, BigInt(Math.trunc(((sum * 256)))));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 265311;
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
