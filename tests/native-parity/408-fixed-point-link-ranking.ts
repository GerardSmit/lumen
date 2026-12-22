function Run(data: Int32Array): bigint {
    let scores: Int32Array = new Int32Array(64);
    let next: Int32Array = new Int32Array(64);
    scores.fill(100000);
    for (let round: number = 0; (round < 24); (round = ((round + 1) | 0))) {
        next.fill(15000);
        for (let node: number = 0; (node < scores.length); (node = ((node + 1) | 0))) {
            let edgeWeight: number = (((Math.imul(scores[node], 85) | 0) / 400) | 0);
            for (let target: number = 0; (target < 4); (target = ((target + 1) | 0))) {
                (next[((data[(((Math.imul(node, 4) | 0) + target) | 0)] & 63) | 0)] = ((next[((data[(((Math.imul(node, 4) | 0) + target) | 0)] & 63) | 0)] + edgeWeight) | 0));
            }
        }
        ([scores, next] = ([next, scores]).cloneValue());
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < scores.length); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((i + 1) | 0)))) * BigInt(scores[i]))))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 293352;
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
