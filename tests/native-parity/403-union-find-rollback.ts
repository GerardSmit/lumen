import * as _dotnetCollections from "./support/collections.ts";

function Root(parents: Int32Array, node: number): number {
    while ((parents[node] !== node)) {
        (node = parents[node]);
    }
    return node;
}

function Run(data: Int32Array): bigint {
    let parents: Int32Array = new Int32Array(64);
    let sizes: Int32Array = new Int32Array(64);
    for (let i: number = 0; (i < parents.length); (i = ((i + 1) | 0))) {
        (parents[i] = i);
        (sizes[i] = 1);
    }
    let changes: ([number, number])[] = [];
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let left: number = Root(parents, ((data[i] & 63) | 0));
        let right: number = Root(parents, ((data[(((((i + 311) | 0)) & 1023) | 0)] & 63) | 0));
        if ((left !== right)) {
            if ((sizes[left] < sizes[right])) {
                ([left, right] = ([right, left]).cloneValue());
            }
            (parents[right] = left);
            (sizes[left] = ((sizes[left] + sizes[right]) | 0));
            changes.push(([right, left]).cloneValue());
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), sizes[left]) | 0)))));
        if (((((i & 31) | 0)) === 31)) {
            let change: [number, number] = new ValueTuple();
            for (let undo: number = 0; ((undo < 22) && _dotnetCollections.tryTake(changes, { get value(): [number, number] { return change; }, set value(_reference1Value: [number, number]) { change = _reference1Value; } }, new ValueTuple(), false, true)); (undo = ((undo + 1) | 0))) {
                (parents[change.Child] = change.Child);
                (sizes[change.Parent] = ((sizes[change.Parent] - sizes[change.Child]) | 0));
            }
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 289757;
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
