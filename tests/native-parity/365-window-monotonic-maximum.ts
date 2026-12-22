import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let deque: _dotnetCollections.LinkedList<number> = new _dotnetCollections.LinkedList<number>();
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let first!: _dotnetCollections.LinkedListNode<number>;
        if ((((value1: _dotnetCollections.LinkedListNode<number>) => (value1 != null && ((first = value1), true)))(deque.First) && (first.Value <= ((i - 33) | 0)))) {
            deque.RemoveFirst();
        }
        let tail!: _dotnetCollections.LinkedListNode<number>;
        while ((((value2: _dotnetCollections.LinkedListNode<number>) => (value2 != null && ((tail = value2), true)))(deque.Last) && (data[tail.Value] <= data[i]))) {
            deque.RemoveLast();
        }
        deque.AddLast(i);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), data[(deque.First)!.Value]) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 262435;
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
