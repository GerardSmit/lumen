const nodes = 60000;
const edges = 480000;
const infinity = 0x7FFFFFFF;
let seed = 7;

function nextRandom(): number {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed >>> 8;
}

class MinHeap {
    // Each entry occupies two neighboring words, as in the source struct.
    private readonly entries = new Int32Array(edges * 2);
    count = 0;

    push(node: number, key: number): void {
        const entries = this.entries;
        let i = this.count++;
        while (i > 0) {
            const parent = (i - 1) >>> 1;
            if (entries[2 * parent + 1] <= key) break;
            entries[2 * i] = entries[2 * parent];
            entries[2 * i + 1] = entries[2 * parent + 1];
            i = parent;
        }
        entries[2 * i] = node;
        entries[2 * i + 1] = key;
    }

    pop(): [number, number] {
        const entries = this.entries;
        const topNode = entries[0];
        const topKey = entries[1];
        const count = --this.count;
        const lastNode = entries[2 * count];
        const lastKey = entries[2 * count + 1];
        let i = 0;
        for (;;) {
            let child = 2 * i + 1;
            if (child >= count) break;
            if (child + 1 < count && entries[2 * child + 3] < entries[2 * child + 1]) child++;
            if (lastKey <= entries[2 * child + 1]) break;
            entries[2 * i] = entries[2 * child];
            entries[2 * i + 1] = entries[2 * child + 1];
            i = child;
        }
        entries[2 * i] = lastNode;
        entries[2 * i + 1] = lastKey;
        return [topNode, topKey];
    }
}

function dijkstra(first: Int32Array, target: Int32Array, weight: Int32Array, dist: Int32Array, heap: MinHeap, source: number): void {
    for (let i = 0; i < dist.length; i++) dist[i] = infinity;
    dist[source] = 0;
    heap.push(source, 0);
    while (heap.count > 0) {
        const [u, distance] = heap.pop();
        if (distance > dist[u]) continue;
        for (let e = first[u]; e < first[u + 1]; e++) {
            const v = target[e];
            const next = distance + weight[e];
            if (next < dist[v]) {
                dist[v] = next;
                heap.push(v, next);
            }
        }
    }
}

function main(): void {
    const from = new Int32Array(edges);
    const to = new Int32Array(edges);
    const cost = new Int32Array(edges);
    const first = new Int32Array(nodes + 1);
    const target = new Int32Array(edges);
    const weight = new Int32Array(edges);
    const fill = new Int32Array(nodes);
    const dist = new Int32Array(nodes);
    const heap = new MinHeap();
    for (let e = 0; e < edges; e++) {
        from[e] = nextRandom() % nodes;
        to[e] = nextRandom() % nodes;
        cost[e] = 1 + nextRandom() % 1000;
        first[from[e] + 1]++;
    }
    for (let i = 0; i < nodes; i++) first[i + 1] += first[i];
    for (let i = 0; i < nodes; i++) fill[i] = first[i];
    for (let e = 0; e < edges; e++) {
        const slot = fill[from[e]]++;
        target[slot] = to[e];
        weight[slot] = cost[e];
    }
    let total = 0;
    let reached = 0;
    let longest = 0;
    for (let s = 0; s < 3; s++) {
        dijkstra(first, target, weight, dist, heap, s * 9973);
        for (const distance of dist) {
            if (distance === infinity) continue;
            reached++;
            total += distance;
            longest = Math.max(longest, distance);
        }
    }
    console.log(reached);
    console.log(total);
    console.log(longest);
}

main();
