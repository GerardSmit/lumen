function Visit(at: number, previous: number, edges: (([number, number])[])[], seen: Int32Array, timer: { value: number }, checksum: { value: bigint }): number {
    (seen[at] = (timer.value = ((timer.value + 1) | 0)));
    let low: number = seen[at];
    for (const edge of edges[at]) {
        if ((edge.Id === previous)) {
            continue;
        }
        if ((seen[edge.Target] > 0)) {
            (low = (Math.min(low, seen[edge.Target]) | 0));
        }
        else {
            let reachable: number = Visit(edge.Target, edge.Id, edges, seen, timer, checksum);
            if ((reachable > seen[at])) {
                (checksum.value = BigInt.asIntN(64, (checksum.value + BigInt((Math.imul(edge.Id, edge.Id) | 0)))));
            }
            (low = (Math.min(low, reachable) | 0));
        }
    }
    return low;
}

function Run(data: Int32Array): bigint {
    let edges: (([number, number])[])[] = new Array<([number, number])[]>(64).fill(null!);
    for (let vertex: number = 0; (vertex < edges.length); (vertex = ((vertex + 1) | 0))) {
        (edges[vertex] = []);
    }
    for (let vertex: number = 1; (vertex < edges.length); (vertex = ((vertex + 1) | 0))) {
        edges[((vertex - 1) | 0)].push(([vertex, vertex]).cloneValue());
        edges[vertex].push(([((vertex - 1) | 0), vertex]).cloneValue());
    }
    for (let i: number = 0; (i < 192); (i = ((i + 1) | 0))) {
        let from: number = ((data[i] & 63) | 0);
        let to: number = (((((from & ((~7) | 0)) | 0)) | (((data[((i + 192) | 0)] & 7) | 0))) | 0);
        edges[from].push(([to, ((i + 64) | 0)]).cloneValue());
        edges[to].push(([from, ((i + 64) | 0)]).cloneValue());
    }
    for (let block: number = 0; (block < 7); (block = ((block + 1) | 0))) {
        if (((((data[(Math.imul(6, block) | 0)] & 1) | 0)) === 0)) {
            continue;
        }
        let from: number = (((Math.imul(8, block) | 0) + 1) | 0);
        let to: number = ((from + 9) | 0);
        edges[from].push(([to, ((block + 256) | 0)]).cloneValue());
        edges[to].push(([from, ((block + 256) | 0)]).cloneValue());
    }
    let seen: Int32Array = new Int32Array(64);
    let timer: number = 0;
    let checksum: bigint = BigInt(0);
    Visit(0, ((-1) | 0), edges, seen, { get value(): number { return timer; }, set value(_reference1Value: number) { timer = _reference1Value; } }, { get value(): bigint { return checksum; }, set value(_reference2Value: bigint) { checksum = _reference2Value; } });
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 291195;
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
