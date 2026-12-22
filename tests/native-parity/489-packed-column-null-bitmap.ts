const DataLength: number = 2211;

const Repetitions: number = 64;

function Run(data: Uint8Array, start: number): bigint {
    let fields: number = ((data.length - start) | 0);
    let presence: Uint8Array = new Uint8Array((((((fields + 7) | 0)) / 8) | 0));
    presence.fill(0);
    for (let i: number = 0; (i < fields); (i = ((i + 1) | 0))) {
        if (((((data[((start + i) | 0)] & 7) | 0)) !== 0)) {
            (presence[((i / 8) | 0)] = ((presence[((i / 8) | 0)] | ((((1 << (((i % 8) | 0))) | 0)) & 255)) & 255));
        }
    }
    let result: bigint = BigInt(0);
    for (let i: number = 0; (i < presence.length); (i = ((i + 1) | 0))) {
        (result = BigInt.asUintN(64, (result + BigInt.asUintN(64, (BigInt(presence[i]) * (BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(i)) + BigInt(1)))))))));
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
