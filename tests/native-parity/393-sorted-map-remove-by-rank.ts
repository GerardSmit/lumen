import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let sorted: _dotnetCollections.SortedList<number, number> = new _dotnetCollections.SortedList<number, number>();
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let key: number = data[i];
        sorted.set(key, ((i + 1) | 0));
        if (((((i & 3) | 0)) === 3)) {
            let rank: number = (((((key + 17) | 0)) % sorted.Count) | 0);
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((sorted.Keys[rank] + 1) | 0)), sorted.Values[rank]) | 0)))));
            sorted.RemoveAt(rank);
        }
    }
    return BigInt.asIntN(64, (checksum + BigInt(sorted.Count)));
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 282567;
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
