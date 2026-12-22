const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let camera: number = 0;
    let velocity: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let follow: number = (((Math.imul(5, a) | 0) + b) | 0);
        let displacement: number = ((follow - camera) | 0);
        let desired: number = ((displacement - Math.min(Math.max(displacement, ((-9) | 0)), 9)) | 0);
        (velocity = ((((((Math.imul(3, velocity) | 0) + desired) | 0)) / 4) | 0));
        (camera = ((camera + velocity) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(camera, 5) | 0) + velocity) | 0)))));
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
