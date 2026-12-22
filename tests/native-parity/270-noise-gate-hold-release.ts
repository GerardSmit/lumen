const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let hold: number = 0;
    let gain: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let sample: number = (((((i & 127) | 0)) < 48) ? (((Math.imul(2, a) | 0) + b) | 0) : (((Math.imul(13, a) | 0) + b) | 0));
        if (((Math.abs(sample) | 0) >= 281)) {
            (hold = 11);
        }
        else {
            if ((hold > 0)) {
                (hold = ((hold - 1) | 0));
            }
        }
        (gain = ((hold > 0) ? (Math.min(64, ((gain + 8) | 0)) | 0) : (Math.max(0, ((gain - 3) | 0)) | 0)));
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(sample)) * BigInt(gain))) / BigInt(64))) + BigInt((Math.imul(11, hold) | 0)))))));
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
