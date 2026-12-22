const DataLength: number = 2211;

const Repetitions: number = 64;

function Run(data: Uint8Array, start: number): bigint {
    let offsets: Int32Array = new Int32Array(128);
    let position: number = start;
    for (let i: number = 0; (i < offsets.length); (i = ((i + 1) | 0))) {
        (offsets[i] = position);
        (position = ((position + ((1 + (((data[position] & 15) | 0))) | 0)) | 0));
    }
    let result: bigint = BigInt(0);
    for (let i: number = 0; (i < offsets.length); (i = ((i + 1) | 0))) {
        (result = BigInt.asUintN(64, (result + BigInt((Math.imul(((((i + 1) | 0)) >>> 0), (offsets[((data[((position + i) | 0)] & 127) | 0)] >>> 0)) >>> 0)))));
    }
    return result;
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
