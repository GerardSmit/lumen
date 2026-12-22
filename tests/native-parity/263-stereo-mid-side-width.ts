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
        let left: number = (((Math.imul(9, a) | 0) + b) | 0);
        let right: number = (((Math.imul(9, c) | 0) + d) | 0);
        let mid: number = ((left + right) | 0);
        let side: number = ((left - right) | 0);
        let width: number = ((32 + (((e + 32) | 0))) | 0);
        let wideLeft: number = (((Math.imul(64, mid) | 0) + (Math.imul(side, width) | 0)) | 0);
        let wideRight: number = (((Math.imul(64, mid) | 0) - (Math.imul(side, width) | 0)) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(wideLeft)) * BigInt((BigInt(((f + 33) | 0)))))) + BigInt.asIntN(64, (3n * BigInt(wideRight))))))));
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
