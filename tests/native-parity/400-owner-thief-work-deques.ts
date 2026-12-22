import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let queues: (_dotnetCollections.LinkedList<number>)[] = new Array<_dotnetCollections.LinkedList<number>>(4).fill(null!);
    for (let lane: number = 0; (lane < queues.length); (lane = ((lane + 1) | 0))) {
        (queues[lane] = new _dotnetCollections.LinkedList<number>());
    }
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < data.length); (tick = ((tick + 1) | 0))) {
        let action: number = data[tick];
        let owner: number = ((action & 3) | 0);
        queues[owner].AddLast(((tick + 1) | 0));
        if (((((action & 4) | 0)) === 0)) {
            continue;
        }
        let worker: number = (((((action >> 3) | 0)) & 3) | 0);
        let own!: _dotnetCollections.LinkedListNode<number>;
        if (((value1: _dotnetCollections.LinkedListNode<number>) => (value1 != null && ((own = value1), true)))(queues[worker].Last)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(own.Value, (((worker + 1) | 0))) | 0)))));
            queues[worker].RemoveLast();
        }
        else {
            let stolen!: _dotnetCollections.LinkedListNode<number>;
            if (((value2: _dotnetCollections.LinkedListNode<number>) => (value2 != null && ((stolen = value2), true)))(queues[owner].First)) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(stolen.Value, (((worker + 5) | 0))) | 0)))));
                queues[owner].RemoveFirst();
            }
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 287600;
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
