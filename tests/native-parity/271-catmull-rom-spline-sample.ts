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
        let t: number = (((e & 15) | 0));
        let t2: number = (Math.imul(t, t) | 0);
        let t3: number = (Math.imul(t2, t) | 0);
        let interpolated: number = (((((((Math.imul(8192, b) | 0) + (Math.imul((Math.imul(256, (((((-a) | 0) + c) | 0))) | 0), t) | 0)) | 0) + (Math.imul((Math.imul(16, ((((((((Math.imul(2, a) | 0) - (Math.imul(5, b) | 0)) | 0) + (Math.imul(4, c) | 0)) | 0) - d) | 0))) | 0), t2) | 0)) | 0) + (Math.imul((((((((((-a) | 0) + (Math.imul(3, b) | 0)) | 0) - (Math.imul(3, c) | 0)) | 0) + d) | 0)), t3) | 0)) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((interpolated / 256) | 0)), (((f + 33) | 0))) | 0)))));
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
