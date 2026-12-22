const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let wave: Int32Array = new Int32Array([((-120) | 0), ((-94) | 0), 72, 235, 324, 76, ((-134) | 0), ((-184) | 0), ((-315) | 0), ((-245) | 0), ((-171) | 0), ((-53) | 0), 2, 123, 241, ((-61) | 0)]);
    let phase: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let speed: number = ((113 + (((a & 127) | 0))) | 0);
        (phase = (((((phase + speed) | 0)) & 4095) | 0));
        let index: number = ((phase >> 8) | 0);
        let frac: number = ((phase & 255) | 0);
        let current: number = wave[index];
        let next: number = wave[(((((index + 1) | 0)) & 15) | 0)];
        let sample: number = ((((((Math.imul(current, (((256 - frac) | 0))) | 0) + (Math.imul(next, frac) | 0)) | 0)) / 256) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(sample, (((b + 33) | 0))) | 0)))));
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
