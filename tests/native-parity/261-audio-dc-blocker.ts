const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let lastInput: number = 0;
    let lastOutput: number = 0;
    let bias: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        if (((((i & 31) | 0)) === 0)) {
            (bias = (Math.imul((((a & 7) | 0)), 47) | 0));
        }
        let dry: number = ((((bias + (Math.imul(3, b) | 0)) | 0) + c) | 0);
        let highpass: number = ((((dry - lastInput) | 0) + (((Math.imul(61, lastOutput) | 0) / 64) | 0)) | 0);
        (lastInput = dry);
        (lastOutput = highpass);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(highpass, (((d + 33) | 0))) | 0)))));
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
