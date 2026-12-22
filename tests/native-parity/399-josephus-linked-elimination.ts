import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let alive: _dotnetCollections.LinkedList<number> = new _dotnetCollections.LinkedList<number>();
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        alive.AddLast(i);
    }
    let cursor: _dotnetCollections.LinkedListNode<number> = (alive.First)!;
    let checksum: bigint = BigInt(0);
    for (let round: number = 0; (round < data.length); (round = ((round + 1) | 0))) {
        let skip: number = ((data[round] & 7) | 0);
        for (let i: number = 0; (i < skip); (i = ((i + 1) | 0))) {
            (cursor = (cursor.Next ?? (alive.First)!));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((round + 1) | 0)), cursor.Value) | 0)))));
        let next: _dotnetCollections.LinkedListNode<number> = (cursor.Next ?? (alive.First)!);
        alive.Remove(cursor);
        (cursor = next);
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 286881;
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
