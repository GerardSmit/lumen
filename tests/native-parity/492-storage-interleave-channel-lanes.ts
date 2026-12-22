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
    let channelLength: number = (((((data.length - start) | 0)) / 3) | 0);
    let interleaved: Uint8Array = new Uint8Array((Math.imul(3, channelLength) | 0));
    for (let channel: number = 0; (channel < 3); (channel = ((channel + 1) | 0))) {
        let plane: Uint8Array = data.subarray(((start + (Math.imul(channelLength, channel) | 0)) | 0), (((start + (Math.imul(channelLength, channel) | 0)) | 0) + channelLength));
        for (let i: number = 0; (i < plane.length); (i = ((i + 1) | 0))) {
            (interleaved[(((Math.imul(3, i) | 0) + channel) | 0)] = plane[i]);
        }
    }
    return Sum(interleaved);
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
