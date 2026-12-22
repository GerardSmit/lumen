const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let thresholds: Int32Array = new Int32Array([16, 27, 38, 48, 57, 64, 64, 64]);
    let aliases: Int32Array = new Int32Array([5, 6, 6, 7, 7, 5, 6, 7]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let slot: number = ((a & 7) | 0);
        let selected: number = ((((b + 32) | 0) < thresholds[slot]) ? slot : aliases[slot]);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((selected + 1) | 0)))) * BigInt((BigInt(((i + 1) | 0)))))) + BigInt((Math.imul((((selected + 1) | 0)), c) | 0)))))));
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
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Run(input))));
    }
    console.log(String(checksum));
    return;
}

main();
