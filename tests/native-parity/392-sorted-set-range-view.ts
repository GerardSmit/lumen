import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let keys: _dotnetCollections.SortedSet<number> = new _dotnetCollections.SortedSet<number>();
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let key: number = data[i];
        if (((((i & 3) | 0)) === 3)) {
            keys.Remove(key);
        }
        else {
            keys.Add(key);
        }
        let first: number = (Math.max(0, ((key - 13) | 0)) | 0);
        let rank: number = 0;
        for (const current of keys.GetViewBetween(first, ((key + 7) | 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((rank = ((rank + 1) | 0)), current) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 281848;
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
