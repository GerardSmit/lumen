import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let tabs: _dotnetCollections.OrderedDictionary<number, number> = new _dotnetCollections.OrderedDictionary<number, number>();
    for (let i: number = 0; (i < 32); (i = ((i + 1) | 0))) {
        tabs.Add(i, data[i]);
    }
    let checksum: bigint = BigInt(0);
    for (const action of data) {
        let from: number = ((action & 31) | 0);
        let destination: number = (((((action >> 3) | 0)) & 31) | 0);
        let tab: { Key: number; Value: number } = tabs.GetAt(from);
        tabs.RemoveAt(from);
        tabs.Insert(destination, tab.Key, (((((tab.Value + action) | 0)) & 255) | 0));
        let active: { Key: number; Value: number } = tabs.GetAt((((((destination + 7) | 0)) & 31) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((active.Key + 1) | 0)), (((active.Value + 1) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 281129;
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
