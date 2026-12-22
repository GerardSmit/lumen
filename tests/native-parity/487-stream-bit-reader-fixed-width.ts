import * as _dotnetMemory from "./support/memory.ts";

const DataLength: number = 2211;

const Repetitions: number = 64;

function Run(data: Uint8Array, start: number): bigint {
    let input: _dotnetMemory.MemoryStream = new _dotnetMemory.MemoryStream(data, start, ((data.length - start) | 0), false);
    let pending: number = 0;
    let available: number = 0;
    let result: bigint = BigInt(0);
    for (let i: number = 0; (i < 200); (i = ((i + 1) | 0))) {
        if ((available < 5)) {
            (pending = ((pending | (((input.ReadByte() >>> 0) << available) >>> 0)) >>> 0));
            (available = ((available + 8) | 0));
        }
        (result = BigInt.asUintN(64, (result + BigInt((Math.imul((((pending & 31) >>> 0)), ((((i + 1) | 0)) >>> 0)) >>> 0)))));
        (pending = ((pending >>> 5) >>> 0));
        (available = ((available - 5) | 0));
    }
    if ((input.Position !== BigInt(125))) {
        throw new Error("The bit reader consumed bytes beyond the last field.");
    }
    let following: number = input.ReadByte();
    return BigInt.asUintN(64, (BigInt.asUintN(64, (result * BigInt(257))) + BigInt(((((following + 1) | 0)) >>> 0))));
}

function main(): void {
    let state: number = 2634237721;
    let data: Uint8Array = new Uint8Array(DataLength);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    let checksum: bigint = Run(data.slice(0, 125), 0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((i & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
