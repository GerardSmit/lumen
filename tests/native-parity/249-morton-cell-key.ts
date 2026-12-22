const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let x: number = ((a + 32) | 0);
        let y: number = ((b + 32) | 0);
        let z: number = ((c + 32) | 0);
        let key: number = 0;
        for (let bit: number = 0; (bit < 6); (bit = ((bit + 1) | 0))) {
            (key = ((key | ((((((((x >> bit) | 0)) & 1) | 0)) << ((Math.imul(3, bit) | 0))) | 0)) | 0));
            (key = ((key | ((((((((y >> bit) | 0)) & 1) | 0)) << ((((Math.imul(3, bit) | 0) + 1) | 0))) | 0)) | 0));
            (key = ((key | ((((((((z >> bit) | 0)) & 1) | 0)) << ((((Math.imul(3, bit) | 0) + 2) | 0))) | 0)) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(key)) * BigInt((BigInt(((d + 33) | 0)))))))));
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
