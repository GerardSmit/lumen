function Run(data: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let best: number = 0;
        let selected: number = ((-1) | 0);
        for (let shard: number = 0; (shard < 7); (shard = ((shard + 1) | 0))) {
            if ((shard === (((((i >> 5) | 0)) % 7) | 0))) {
                continue;
            }
            let score: number = (((((((Math.imul(data[i], 577) | 0) + i) | 0)) >>> 0) ^ (Math.imul(((((shard + 1) | 0)) >>> 0), 2654435761) >>> 0)) >>> 0);
            (score = (Math.imul((((score ^ (((score >>> 15) >>> 0))) >>> 0)), 2246822519) >>> 0));
            (score = ((score ^ ((score >>> 13) >>> 0)) >>> 0));
            if (((selected < 0) || (score > best))) {
                (best = score);
                (selected = shard);
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((selected + 1) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 260278;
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
