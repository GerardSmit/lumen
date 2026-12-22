function Run(data: Int32Array): bigint {
    let offsets: Int32Array = new Int32Array(33);
    let columns: Int32Array = new Int32Array(data.length);
    let values: Int32Array = new Int32Array(data.length);
    for (let row: number = 0; (row < 32); (row = ((row + 1) | 0))) {
        (offsets[((row + 1) | 0)] = ((((offsets[row] + 1) | 0) + (((data[row] & 15) | 0))) | 0));
        for (let entry: number = offsets[row]; (entry < offsets[((row + 1) | 0)]); (entry = ((entry + 1) | 0))) {
            (columns[entry] = (((Math.imul((((entry - offsets[row]) | 0)), 2) | 0) + (((data[row] >> 7) | 0))) | 0));
            (values[entry] = ((data[((entry + 512) | 0)] + 1) | 0));
        }
    }
    let transposed: (([number, number])[])[] = new Array<([number, number])[]>(32).fill(null!);
    for (let column: number = 0; (column < 32); (column = ((column + 1) | 0))) {
        (transposed[column] = []);
    }
    for (let row: number = 0; (row < 32); (row = ((row + 1) | 0))) {
        for (let entry: number = offsets[row]; (entry < offsets[((row + 1) | 0)]); (entry = ((entry + 1) | 0))) {
            transposed[columns[entry]].push(([row, values[entry]]).cloneValue());
        }
    }
    let checksum: bigint = BigInt(0);
    for (let column: number = 0; (column < 32); (column = ((column + 1) | 0))) {
        for (let index: number = 0; (index < transposed[column].length); (index = ((index + 1) | 0))) {
            let cell: [number, number] = (transposed[column][index]).cloneValue();
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((Math.imul((Math.imul((((column + 1) | 0)), (((index + 1) | 0))) | 0), (((cell.Row + 1) | 0))) | 0), cell.Value) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 272501;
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
