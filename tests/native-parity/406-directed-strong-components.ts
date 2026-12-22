import * as _dotnetCollections from "./support/collections.ts";

function Finish(node: number, graph: ((number)[])[], seen: (boolean)[], order: (number)[]): void {
    if (seen[node]) {
        return;
    }
    (seen[node] = true);
    for (const next of graph[node]) {
        Finish(next, graph, seen, order);
    }
    order.push(node);
}

function Members(node: number, graph: ((number)[])[], seen: (boolean)[]): number {
    if (seen[node]) {
        return 0;
    }
    (seen[node] = true);
    let sum: number = ((node + 1) | 0);
    for (const next of graph[node]) {
        (sum = ((sum + Members(next, graph, seen)) | 0));
    }
    return sum;
}

function Run(data: Int32Array): bigint {
    let forward: ((number)[])[] = new Array<(number)[]>(64).fill(null!);
    let backward: ((number)[])[] = new Array<(number)[]>(64).fill(null!);
    for (let i: number = 0; (i < 64); (i = ((i + 1) | 0))) {
        (forward[i] = []);
        (backward[i] = []);
    }
    for (let i: number = 0; (i < 256); (i = ((i + 1) | 0))) {
        let from: number = ((data[i] & 63) | 0);
        let to: number = (((((from & ((~7) | 0)) | 0)) + (((data[((i + 256) | 0)] & 15) | 0))) | 0);
        (to = (Math.min(to, 63) | 0));
        forward[from].push(to);
        backward[to].push(from);
    }
    let order: (number)[] = [];
    let seen: (boolean)[] = new Array<boolean>(64).fill(false);
    for (let i: number = 0; (i < 64); (i = ((i + 1) | 0))) {
        Finish(i, forward, seen, order);
    }
    seen.fill(false);
    let checksum: bigint = BigInt(0);
    let node: number = 0;
    while (_dotnetCollections.tryTake(order, { get value(): number { return node; }, set value(_reference1Value: number) { node = _reference1Value; } }, 0, false, true)) {
        let sum: number = Members(node, backward, seen);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(sum, sum) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 291914;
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
