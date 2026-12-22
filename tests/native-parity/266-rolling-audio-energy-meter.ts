const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let energy: Int32Array = new Int32Array(23);
    let slot: number = 0;
    let rolling: number = 0;
    let peak: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let sample: number = (((Math.imul(a, 15) | 0) + b) | 0);
        let square: number = (Math.imul(sample, sample) | 0);
        (rolling = ((rolling + ((square - energy[slot]) | 0)) | 0));
        (energy[slot] = square);
        (slot = (((((slot + 1) | 0)) % 23) | 0));
        (peak = (Math.max(((rolling / 23) | 0), ((peak - 1000) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt(peak) + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(square)) * BigInt((BigInt(((c + 33) | 0)))))))))));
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
