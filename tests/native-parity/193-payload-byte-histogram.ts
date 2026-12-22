const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    let counts: Int32Array = new Int32Array(256);
    counts.fill(0);
    for (const value of data.subarray(start)) {
        (counts[value] = ((counts[value] + 1) | 0));
    }
    for (let i: number = 0; (i < counts.length); (i = ((i + 1) | 0))) {
        (result = BigInt.asUintN(64, (result + BigInt((Math.imul(((((i + 1) | 0)) >>> 0), (((Math.imul(counts[i], counts[i]) | 0)) >>> 0)) >>> 0)))));
    }
    return result;
}

function main(): void {
    let data: Uint8Array = new Uint8Array(DataLength);
    let state: number = 2060018641;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
