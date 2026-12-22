const Nodes: number = 200000;

const Edges: number = 1000000;

const Rounds: number = 4;

let seed: number = 424242;

function NextRandom(): number {
    (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
    return seed;
}

function Shuffle(items: Int32Array): void {
    for (let i: number = ((items.length - 1) | 0); (i > 0); (i = ((i - 1) | 0))) {
        let j: number = ((((NextRandom() % ((((i + 1) | 0)) >>> 0)) >>> 0)) | 0);
        ([items[i], items[j]] = ([items[j], items[i]]).cloneValue());
    }
}

function Sort(first: Int32Array, target: Int32Array, indegree: Int32Array, order: Int32Array, depth: Int32Array): number {
    let head: number = 0;
    let tail: number = 0;
    for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
        if ((indegree[i] === 0)) {
            (order[(tail++)] = i);
        }
    }
    while ((head < tail)) {
        let u: number = order[(head++)];
        for (let e: number = first[u]; (e < first[((u + 1) | 0)]); (e = ((e + 1) | 0))) {
            let v: number = target[e];
            if ((((depth[u] + 1) | 0) > depth[v])) {
                (depth[v] = ((depth[u] + 1) | 0));
            }
            if (((indegree[v] = ((indegree[v] - 1) | 0)) === 0)) {
                (order[(tail++)] = v);
            }
        }
    }
    return tail;
}

function main(): void {
    let rank: Int32Array = new Int32Array(Nodes);
    let from: Int32Array = new Int32Array(Edges);
    let to: Int32Array = new Int32Array(Edges);
    let first: Int32Array = new Int32Array(((Nodes + 1) | 0));
    let fill: Int32Array = new Int32Array(Nodes);
    let target: Int32Array = new Int32Array(Edges);
    let indegree: Int32Array = new Int32Array(Nodes);
    let order: Int32Array = new Int32Array(Nodes);
    let depth: Int32Array = new Int32Array(Nodes);
    let checksum: bigint = BigInt(0);
    let longest: number = 0;
    let sorted: number = 0;
    for (let round: number = 0; (round < Rounds); (round = ((round + 1) | 0))) {
        for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
            (rank[i] = i);
        }
        Shuffle(rank);
        for (let i: number = 0; (i <= Nodes); (i = ((i + 1) | 0))) {
            (first[i] = 0);
        }
        for (let e: number = 0; (e < Edges); (e = ((e + 1) | 0))) {
            let a: number = ((((NextRandom() % Nodes) >>> 0)) | 0);
            let b: number = ((((NextRandom() % Nodes) >>> 0)) | 0);
            if ((a === b)) {
                (b = (((((b + 1) | 0)) % Nodes) | 0));
            }
            if ((a > b)) {
                ([a, b] = ([b, a]).cloneValue());
            }
            (from[e] = rank[a]);
            (to[e] = rank[b]);
            (first[((from[e] + 1) | 0)] = ((first[((from[e] + 1) | 0)] + 1) | 0));
        }
        for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
            (first[((i + 1) | 0)] = ((first[((i + 1) | 0)] + first[i]) | 0));
        }
        for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
            (fill[i] = first[i]);
            (indegree[i] = 0);
            (depth[i] = 0);
        }
        for (let e: number = 0; (e < Edges); (e = ((e + 1) | 0))) {
            (target[(() => { const prior = fill[from[e]]; fill[from[e]] = ((prior + 1) | 0); return prior; })()] = to[e]);
            (indegree[to[e]] = ((indegree[to[e]] + 1) | 0));
        }
        let count: number = Sort(first, target, indegree, order, depth);
        (sorted = ((sorted + count) | 0));
        for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(order[i])) * BigInt((BigInt(((i % 1009) | 0)))))))));
            (longest = (Math.max(longest, depth[order[i]]) | 0));
        }
    }
    console.log(String(sorted));
    console.log(String(longest));
    console.log(String(checksum));
    return;
}

main();
