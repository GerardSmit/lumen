function Run(data: Int32Array): bigint {
    let coordinates: ([number, number, number])[] = Array.from({ length: data.length }, () => new ValueTuple());
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (coordinates[i] = ([((data[i] & 31) | 0), i, ((1 + (((data[i] >> 5) | 0))) | 0)]).cloneValue());
    }
    coordinates.sort((a, b) => a.CompareTo(b));
    let offsets: Int32Array = new Int32Array(33);
    let columns: Int32Array = new Int32Array(data.length);
    let values: Int32Array = new Int32Array(data.length);
    for (let i: number = 0; (i < coordinates.length); (i = ((i + 1) | 0))) {
        let entry: [number, number, number] = (coordinates[i]).cloneValue();
        (offsets[((entry.Row + 1) | 0)] = ((offsets[((entry.Row + 1) | 0)] + 1) | 0));
        (columns[i] = entry.Column);
        (values[i] = entry.Value);
    }
    for (let row: number = 1; (row < offsets.length); (row = ((row + 1) | 0))) {
        (offsets[row] = ((offsets[row] + offsets[((row - 1) | 0)]) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let row: number = 0; (row < 32); (row = ((row + 1) | 0))) {
        for (let i: number = offsets[row]; (i < offsets[((row + 1) | 0)]); (i = ((i + 1) | 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((i + 1) | 0)))) * BigInt((BigInt(((columns[i] + 1) | 0)))))) * BigInt((BigInt(((row + 1) | 0)))))) * BigInt(values[i]))))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 271782;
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
