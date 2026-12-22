const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let coins: number = 0;
    let rescues: number = 0;
    let villages: number = 0;
    let features: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let eventType: number = ((a & 15) | 0);
        if ((eventType === 0)) {
            (coins = ((coins + ((2 + (((b & 7) | 0))) | 0)) | 0));
        }
        if ((eventType === 2)) {
            (rescues = ((rescues + 1) | 0));
        }
        if ((eventType === 3)) {
            (villages = ((villages + 1) | 0));
        }
        if (((coins >= 26) && (rescues >= 3))) {
            (features = ((features | 1) | 0));
        }
        if ((((((features & 1) | 0)) !== 0) && (villages >= 5))) {
            (features = ((features | 2) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt((BigInt(((i + 1) | 0)))) * BigInt.asIntN(64, BigInt(features)))))));
        if ((((((features & 2) | 0)) !== 0) && (rescues >= 7))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt(i) * BigInt.asIntN(64, BigInt(features)))))));
            (coins = (rescues = (villages = (features = 0))));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(((((coins + (Math.imul(3, rescues) | 0)) | 0) + (Math.imul(5, villages) | 0)) | 0)))));
    }
    return checksum;
}

function main(): void {
    let input: Int32Array = new Int32Array((Math.imul(Records, 6) | 0));
    let state: number = 1987;
    for (let i: number = 0; (i < input.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (input[i] = ((((((state >>> 26) >>> 0)) | 0) - 32) | 0));
    }
    for (let i: number = 0; (i < 3); (i = ((i + 1) | 0))) {
        (input[(Math.imul(i, 6) | 0)] = 0);
        (input[(((Math.imul(i, 6) | 0) + 1) | 0)] = 7);
        (input[(Math.imul((((i + 3) | 0)), 6) | 0)] = 2);
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Run(input))));
    }
    console.log(String(checksum));
    return;
}

main();
