const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let distance: number = ((((8 + a) | 0) + 32) | 0);
        let targetSpeed: number = ((b / 8) | 0);
        let projectileSpeed: number = ((8 + (((c & 7) | 0))) | 0);
        let closingSpeed: number = ((projectileSpeed - targetSpeed) | 0);
        let time: number = (((((((distance + closingSpeed) | 0) - 1) | 0)) / closingSpeed) | 0);
        let intercept: number = ((distance + (Math.imul(time, targetSpeed) | 0)) | 0);
        if (((time <= 9) && ((Math.abs(((d + (((Math.imul(e, time) | 0) / 8) | 0)) | 0)) | 0) <= 23))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((intercept + (Math.imul(7, time) | 0)) | 0)), (((f + 33) | 0))) | 0)))));
        }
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
