const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let accumulator: number = 0;
    let frame: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        (accumulator = ((accumulator + ((7 + (Math.imul(2, (((a + 32) | 0))) | 0)) | 0)) | 0));
        let steps: number = (Math.min(((accumulator / 16) | 0), 3) | 0);
        (accumulator = ((accumulator - (Math.imul(16, steps) | 0)) | 0));
        (frame = ((frame + steps) | 0));
        if ((accumulator >= 16)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(frame)) * BigInt((BigInt(((accumulator - 15) | 0)))))))));
            (accumulator = 15);
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(steps)) * BigInt(frame))) + BigInt((Math.imul(accumulator, 3) | 0)))))));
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
