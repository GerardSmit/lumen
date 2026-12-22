function* concat<T>(a: Iterable<T>, b: Iterable<T>): Iterable<T> { yield* a; yield* b; }

function* where<T>(source: Iterable<T>, test: (item: T, i: number) => boolean): Iterable<T> { let i = 0; for (const item of source) if (test(item, i++)) yield item; }

function Run(data: Int32Array): bigint {
    let limit: number = data[0];
    let arranged: Int32Array = new Int32Array(Array.from(concat(where(data, (x: number) => ((x < limit))), where(data, (x: number) => ((x >= limit))))));
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < arranged.length); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), arranged[i]) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 274658;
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
