const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let step: number = 0;
    let timeout: number = 0;
    let combo: Int32Array = new Int32Array([1, 0, 3, 2]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let button: number = ((a & 3) | 0);
        if ((timeout === 0)) {
            (step = 0);
        }
        if ((button === combo[step])) {
            (timeout = 7);
            (step = ((step + 1) | 0));
            if ((step === 4)) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((i + 1) | 0)))) * BigInt(timeout))))));
                (step = 0);
            }
        }
        else {
            if (((((b & 3) | 0)) === 0)) {
                (step = ((button === combo[0]) ? 1 : 0));
                (timeout = ((step === 0) ? 0 : 7));
            }
            else {
                (timeout = (Math.max(0, ((timeout - 1) | 0)) | 0));
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(((step + timeout) | 0)))));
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
