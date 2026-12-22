import * as binary from "./support/binary.ts";

const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    let words: Int32Array = new Int32Array(((data.length / 4) | 0));
    for (let i: number = 0; (i < words.length); (i = ((i + 1) | 0))) {
        (words[i] = binary.view(data.subarray(((Math.imul(i, 4) | 0)))).getInt32(0, true));
    }
    let count: number = (((Math.imul(words.length, 4) | 0) - start) | 0);
    let destination: number = ((1 + ((((((data[data.length - 1] + (Math.imul(3, start) | 0)) | 0)) & 7) | 0))) | 0);
    let copy: Uint8Array = new Uint8Array(((((destination + count) | 0) + 5) | 0));
    copy.subarray().fill(165);
    binary.blockCopy(words, start, copy, destination, count);
    for (const value of copy) {
        (result = (Math.imul((((result ^ value) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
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
