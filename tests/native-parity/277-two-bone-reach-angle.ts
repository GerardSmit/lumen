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
        let first: number = ((8 + (((a & 15) | 0))) | 0);
        let second: number = ((8 + (((b & 15) | 0))) | 0);
        let squared: number = (((Math.imul(c, c) | 0) + (Math.imul(d, d) | 0)) | 0);
        let lower: number = (Math.imul((((first - second) | 0)), (((first - second) | 0))) | 0);
        let upper: number = (Math.imul((((first + second) | 0)), (((first + second) | 0))) | 0);
        let reachable: number = Math.min(Math.max(squared, lower), upper);
        let cosine: number = (((Math.imul(1024, ((((((Math.imul(first, first) | 0) + (Math.imul(second, second) | 0)) | 0) - reachable) | 0))) | 0) / ((Math.imul((Math.imul(2, first) | 0), second) | 0))) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(cosine)) * BigInt((BigInt(((e + 33) | 0)))))) + BigInt((Math.abs(((reachable - squared) | 0)) | 0)))))));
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
