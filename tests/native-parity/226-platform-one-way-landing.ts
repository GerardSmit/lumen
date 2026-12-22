const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let height: number = 96;
    let velocity: number = 0;
    let surface: number = 48;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let before: number = height;
        (velocity = ((velocity - 3) | 0));
        if (((((a & 15) | 0)) === 0)) {
            (velocity = 20);
        }
        (height = ((height + velocity) | 0));
        if (((((velocity < 0) && (before >= surface)) && (height < surface)) && ((((b & 7) | 0)) !== 0))) {
            (height = surface);
            (velocity = 0);
            (checksum = BigInt.asIntN(64, (checksum + BigInt(((i + 1) | 0)))));
        }
        if ((height < ((-32) | 0))) {
            (height = 96);
            (velocity = 0);
            (surface = ((39 + (((c & 15) | 0))) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(height, 3) | 0) + velocity) | 0)))));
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
