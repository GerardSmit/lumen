function Minimum(tree: Int32Array, node: number, left: number, right: number, start: number, end: number): number {
    if (((start >= right) || (end <= left))) {
        return 256;
    }
    if (((start <= left) && (right <= end))) {
        return tree[node];
    }
    let middle: number = (((((left + right) | 0)) / 2) | 0);
    return (Math.min(Minimum(tree, (Math.imul(node, 2) | 0), left, middle, start, end), Minimum(tree, (((Math.imul(node, 2) | 0) + 1) | 0), middle, right, start, end)) | 0);
}

function Run(data: Int32Array): bigint {
    let tree: Int32Array = new Int32Array(512);
    for (let i: number = 0; (i < 256); (i = ((i + 1) | 0))) {
        (tree[((256 + i) | 0)] = data[i]);
    }
    for (let i: number = 255; (i > 0); (i = ((i - 1) | 0))) {
        (tree[i] = (Math.min(tree[(Math.imul(2, i) | 0)], tree[(((Math.imul(2, i) | 0) + 1) | 0)]) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 256; (i < data.length); (i = ((i + 1) | 0))) {
        let position: number = ((256 + data[i]) | 0);
        (tree[position] = data[(((((i + 23) | 0)) & 1023) | 0)]);
        for (let node: number = ((position / 2) | 0); (node > 0); (node = ((node / 2) | 0))) {
            (tree[node] = (Math.min(tree[(Math.imul(2, node) | 0)], tree[(((Math.imul(2, node) | 0) + 1) | 0)]) | 0));
        }
        let start: number = (((((i << 2) | 0)) & 255) | 0);
        let end: number = (Math.min(256, ((((start + 1) | 0) + (((data[i] >> 2) | 0))) | 0)) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), Minimum(tree, 1, 0, 256, start, end)) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 289038;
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
