const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let phase: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        (phase = (((((((phase + 83) | 0) + (((a & 63) | 0))) | 0)) & 4095) | 0));
        let quadrant: number = ((phase >> 10) | 0);
        let ramp: number = ((phase & 1023) | 0);
        let sample: number = ((quadrant === 0) ? ramp : ((quadrant === 1) ? ((1023 - ramp) | 0) : ((quadrant === 2) ? ((-ramp) | 0) : ((ramp - 1023) | 0))));
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(sample)) * BigInt((BigInt(((b + 33) | 0)))))))));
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
