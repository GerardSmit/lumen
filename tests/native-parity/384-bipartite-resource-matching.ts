function Claim(item: number, edges: ((number)[])[], owners: Int32Array, seen: (boolean)[]): boolean {
    for (const resource of edges[item]) {
        if (seen[resource]) {
            continue;
        }
        (seen[resource] = true);
        if (((owners[resource] >= 0) && (!Claim(owners[resource], edges, owners, seen)))) {
            continue;
        }
        (owners[resource] = item);
        return true;
    }
    return false;
}

function Run(data: Int32Array): bigint {
    let edges: ((number)[])[] = new Array<(number)[]>(32).fill(null!);
    (edges[0] = [0, 1]);
    (edges[1] = [1, 2]);
    (edges[2] = [2, 3]);
    (edges[3] = []);
    if (((((data[data.length - 1] & 1) | 0)) === 0)) {
        edges[3].push(0);
    }
    for (let item: number = 4; (item < edges.length); (item = ((item + 1) | 0))) {
        (edges[item] = []);
        for (let resource: number = 4; (resource < 32); (resource = ((resource + 1) | 0))) {
            if (((((data[(((Math.imul(item, 32) | 0) + resource) | 0)] & 15) | 0)) === 0)) {
                edges[item].push(resource);
            }
        }
    }
    let owners: Int32Array = new Int32Array(32);
    owners.fill(((-1) | 0));
    let matched: number = 0;
    for (let item: number = 0; (item < edges.length); (item = ((item + 1) | 0))) {
        if (Claim(item, edges, owners, new Array<boolean>(32).fill(false))) {
            (matched = ((matched + 1) | 0));
        }
    }
    let checksum: bigint = BigInt.asIntN(64, (1024n * BigInt(matched)));
    for (let resource: number = 0; (resource < owners.length); (resource = ((resource + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((resource + 1) | 0)), (((owners[resource] + 1) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 276096;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        let edge: number = (Math.imul((((4 + rep) | 0)), 33) | 0);
        (data[edge] = (((((data[edge] & 15) | 0)) === 0) ? 1 : 0));
        (data[data.length - 1] = ((data[data.length - 1] ^ 1) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
