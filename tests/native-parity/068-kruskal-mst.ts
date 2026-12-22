import * as _dotnetCollections from "./support/collections.ts";

class Edge {
    From: number = 0;

    To: number = 0;

    Weight: number = 0;

    cloneValue(): Edge { return Object.assign(Object.create(Edge.prototype) as Edge, { From: this.From, To: this.To, Weight: this.Weight }); }
}

const Nodes: number = 80000;

const Edges: number = 400000;

let seed: number = 8675309;

function NextRandom(): number {
    (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
    return seed;
}

function Find(parent: Int32Array, x: number): number {
    while ((parent[x] !== x)) {
        (parent[x] = parent[parent[x]]);
        (x = parent[x]);
    }
    return x;
}

function main(): void {
    let edges: (Edge)[] = Array.from({ length: Edges }, () => new Edge());
    let parent: Int32Array = new Int32Array(Nodes);
    let rank: Int32Array = new Int32Array(Nodes);
    for (let e: number = 0; (e < edges.length); (e = ((e + 1) | 0))) {
        (edges[e].From = ((((NextRandom() % Nodes) >>> 0)) | 0));
        (edges[e].To = ((((NextRandom() % Nodes) >>> 0)) | 0));
        (edges[e].Weight = ((((NextRandom() % 100000) >>> 0)) | 0));
    }
    edges.sort((x: Edge, y: Edge) => (_dotnetCollections.compare(x.Weight, y.Weight)));
    for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
        (parent[i] = i);
    }
    let total: bigint = BigInt(0);
    let used: number = 0;
    let heaviest: number = 0;
    for (const edge of edges) {
        if ((used === ((Nodes - 1) | 0))) {
            break;
        }
        let a: number = Find(parent, edge.From);
        let b: number = Find(parent, edge.To);
        if ((a === b)) {
            continue;
        }
        if ((rank[a] < rank[b])) {
            ([a, b] = ([b, a]).cloneValue());
        }
        (parent[b] = a);
        if ((rank[a] === rank[b])) {
            (rank[a] = ((rank[a] + 1) | 0));
        }
        (total = BigInt.asIntN(64, (total + BigInt(edge.Weight))));
        (heaviest = edge.Weight);
        (used = ((used + 1) | 0));
    }
    console.log(String(used));
    console.log(String(((Nodes - used) | 0)));
    console.log(String(total));
    console.log(String(heaviest));
    return;
}

main();
