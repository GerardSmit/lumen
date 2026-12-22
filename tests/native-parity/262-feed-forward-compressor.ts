const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let detector: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let sample: number = (((((i & 127) | 0)) < 48) ? (((Math.imul(2, a) | 0) + b) | 0) : (((Math.imul(29, a) | 0) + b) | 0));
        let peak: number = (Math.abs(sample) | 0);
        (detector = ((peak > detector) ? ((((((Math.imul(3, peak) | 0) + detector) | 0)) / 4) | 0) : (((((peak + (Math.imul(15, detector) | 0)) | 0)) / 16) | 0)));
        let output: number = ((detector <= 231) ? sample : (((Math.imul(sample, (((231 + (((((detector - 231) | 0)) / 4) | 0)) | 0))) | 0) / detector) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(output, (((c + 33) | 0))) | 0)))));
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
