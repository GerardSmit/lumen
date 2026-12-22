import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: bigint = BigInt(0);
    let size: number = (((((data.length - start) | 0)) / 2) | 0);
    let visible: binary.BitArray = new binary.BitArray(data.subarray(start, (start + size)).slice());
    let enabled: binary.BitArray = new binary.BitArray(data.subarray(((start + size) | 0), (((start + size) | 0) + size)).slice());
    visible.And(enabled);
    for (let i: number = 0; (i < visible.Length); (i = ((i + 1) | 0))) {
        if (visible.get(i)) {
            (result = BigInt.asUintN(64, (result + 1n)));
        }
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
