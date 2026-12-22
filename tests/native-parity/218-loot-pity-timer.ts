const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let drought: number = 0;
    let streak: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let roll: number = (((((Math.imul((((a + 32) | 0)), 64) | 0) + b) | 0) + 32) | 0);
        let threshold: number = ((59 + (Math.imul(13, (Math.max(0, ((drought - 17) | 0)) | 0)) | 0)) | 0);
        if (((roll < threshold) || (drought === 48))) {
            (streak = ((streak + 1) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(streak)) * BigInt((BigInt(((i + 1) | 0)))))))));
            (drought = 0);
        }
        else {
            (drought = ((drought + 1) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(drought))));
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
