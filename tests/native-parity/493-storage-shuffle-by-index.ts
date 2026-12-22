const DataLength: number = 2211;

const Repetitions: number = 64;

function Fingerprint(bytes: Uint8Array): number {
    let result: number = 2166136261;
    for (const value of bytes) {
        (result = (Math.imul((((result ^ value) >>> 0)), 16777619) >>> 0));
    }
    return result;
}

function Run(data: Uint8Array, start: number): bigint {
    let shuffled: Uint8Array = new Uint8Array(256);
    let source: Uint8Array = data.subarray(start, (start + shuffled.length));
    for (let i: number = 0; (i < shuffled.length); (i = ((i + 1) | 0))) {
        (shuffled[i] = source[((((((Math.imul(i, 73) | 0) + start) | 0)) & 255) | 0)]);
    }
    return BigInt(Fingerprint(shuffled));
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
