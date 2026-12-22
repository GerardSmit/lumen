const DataLength: number = 2211;

const Repetitions: number = 64;

function Sum(bytes: Uint8Array): bigint {
    let result: number = (Math.imul((((2166136261 ^ (bytes.length >>> 0)) >>> 0)), 16777619) >>> 0);
    for (let i: number = 0; (i < bytes.length); (i = ((i + 1) | 0))) {
        (result = (Math.imul((((result ^ bytes[i]) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function Run(data: Uint8Array, start: number): bigint {
    const Rows: number = 17;
    const Columns: number = 19;
    let transposed: Uint8Array = new Uint8Array((Math.imul(Rows, Columns) | 0));
    for (let row: number = 0; (row < Rows); (row = ((row + 1) | 0))) {
        for (let column: number = 0; (column < Columns); (column = ((column + 1) | 0))) {
            (transposed[(((Math.imul(column, Rows) | 0) + row) | 0)] = data[((((start + (Math.imul(row, Columns) | 0)) | 0) + column) | 0)]);
        }
    }
    return Sum(transposed);
}

function main(): void {
    let state: number = 2634237721;
    let data: Uint8Array = new Uint8Array(DataLength);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((i & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
