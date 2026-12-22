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
    let available: number = ((data.length - start) | 0);
    let unpacked: Uint8Array = new Uint8Array((Math.imul(available, 2) | 0));
    for (let i: number = 0; (i < available); (i = ((i + 1) | 0))) {
        let value: number = data[((start + i) | 0)];
        (unpacked[(Math.imul(2, i) | 0)] = ((((value & 15) | 0)) & 255));
        (unpacked[(((Math.imul(2, i) | 0) + 1) | 0)] = ((((value >> 4) | 0)) & 255));
    }
    return Sum(unpacked);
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
