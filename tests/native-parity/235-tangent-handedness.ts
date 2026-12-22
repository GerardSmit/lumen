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
        let crossX: number = (((Math.imul(b, f) | 0) - (Math.imul(c, e) | 0)) | 0);
        let crossY: number = (((Math.imul(c, d) | 0) - (Math.imul(a, f) | 0)) | 0);
        let crossZ: number = (((Math.imul(a, e) | 0) - (Math.imul(b, d) | 0)) | 0);
        let signedVolume: number = (((((Math.imul(crossX, (((((a + d) | 0) + 1) | 0))) | 0) + (Math.imul(crossY, (((((b + e) | 0) - 2) | 0))) | 0)) | 0) + (Math.imul(crossZ, (((((c + f) | 0) + 3) | 0))) | 0)) | 0);
        let sign: number = ((signedVolume < 0) ? ((-1) | 0) : 1);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(sign, ((((((Math.abs(crossX) | 0) + (Math.abs(crossY) | 0)) | 0) + (Math.abs(crossZ) | 0)) | 0))) | 0)))));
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
