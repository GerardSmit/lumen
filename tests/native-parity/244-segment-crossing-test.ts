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
        let abX: number = ((c - a) | 0);
        let abY: number = ((d - b) | 0);
        let pqX: number = 9;
        let pqY: number = 13;
        let apX: number = ((e - a) | 0);
        let apY: number = ((f - b) | 0);
        let denominator: number = (((Math.imul(abX, pqY) | 0) - (Math.imul(abY, pqX) | 0)) | 0);
        let t: number = (((Math.imul(apX, pqY) | 0) - (Math.imul(apY, pqX) | 0)) | 0);
        let u: number = (((Math.imul(apX, abY) | 0) - (Math.imul(apY, abX) | 0)) | 0);
        if ((denominator < 0)) {
            (denominator = ((-denominator) | 0));
            (t = ((-t) | 0));
            (u = ((-u) | 0));
        }
        if ((((((denominator !== 0) && (t >= 0)) && (t <= denominator)) && (u >= 0)) && (u <= denominator))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(3, t) | 0) + (Math.imul(5, u) | 0)) | 0) + denominator) | 0)))));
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
