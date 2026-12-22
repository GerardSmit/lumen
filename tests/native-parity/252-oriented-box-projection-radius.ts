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
        let e0: number = (((((a & 15) | 0)) + 1) | 0);
        let e1: number = (((((b & 15) | 0)) + 1) | 0);
        let e2: number = (((((c & 15) | 0)) + 1) | 0);
        let tangent: number = (((Math.imul(3, d) | 0) + (Math.imul(4, e) | 0)) | 0);
        let bitangent: number = (((Math.imul(4, d) | 0) - (Math.imul(3, e) | 0)) | 0);
        let projectionRadius: number = (((((Math.imul((Math.abs(tangent) | 0), e0) | 0) + (Math.imul((Math.abs(bitangent) | 0), e1) | 0)) | 0) + (Math.imul((Math.imul(5, (Math.abs(f) | 0)) | 0), e2) | 0)) | 0);
        let planeOffset: number = (((((Math.imul(a, d) | 0) + (Math.imul(b, e) | 0)) | 0) + (Math.imul(c, f) | 0)) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.max(0, ((projectionRadius - (Math.imul(5, (Math.abs(planeOffset) | 0)) | 0)) | 0)) | 0)))));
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
