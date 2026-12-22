function Run(data: Int32Array): bigint {
    let previous: (Set<number>)[] = new Array<Set<number>>(64).fill(null!);
    for (let i: number = 0; (i < 64); (i = ((i + 1) | 0))) {
        (previous[i] = new Set<number>([]));
    }
    for (let i: number = 0; (i < 512); (i = ((i + 1) | 0))) {
        let a: number = ((data[i] & 63) | 0);
        let b: number = ((data[((i + 512) | 0)] & 63) | 0);
        if ((a !== b)) {
            previous[(Math.max(a, b) | 0)].add((Math.min(a, b) | 0));
        }
    }
    let colors: Int32Array = new Int32Array(64);
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < colors.length); (i = ((i + 1) | 0))) {
        let occupied: Set<number> = new Set<number>([]);
        for (const neighbor of previous[i]) {
            occupied.add(colors[neighbor]);
        }
        let color: number = 0;
        while (occupied.has(color)) {
            (color = ((color + 1) | 0));
        }
        (colors[i] = color);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((color + 1) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 292633;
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
