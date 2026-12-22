import * as _dotnetMemory from "./support/memory.ts";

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
    let width: number = ((data.length - start) | 0);
    let first: Uint8Array = new Uint8Array(width);
    let second: Uint8Array = new Uint8Array(width);
    let current: Uint8Array = first.subarray(0, width);
    let next: Uint8Array = second.subarray(0, width);
    current.set(data.subarray(start));
    for (let round: number = 0; (round < 3); (round = ((round + 1) | 0))) {
        (next[0] = current[0]);
        for (let i: number = 1; (i < width); (i = ((i + 1) | 0))) {
            (next[i] = (((((((current[i] + current[((i - 1) | 0)]) | 0)) >> 1) | 0)) & 255));
        }
        let previous: Uint8Array = current;
        (current = next);
        (next = previous);
    }
    return Sum(current);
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
