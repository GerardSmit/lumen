const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let groundWindow: number = 0;
    let inputWindow: number = 0;
    let height: number = 0;
    let velocity: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let grounded: boolean = ((height === 0) && ((((a & 7) | 0)) !== 0));
        (groundWindow = (grounded ? 5 : (Math.max(0, ((groundWindow - 1) | 0)) | 0)));
        (inputWindow = (((((b & 15) | 0)) === 0) ? 6 : (Math.max(0, ((inputWindow - 1) | 0)) | 0)));
        if (((groundWindow > 0) && (inputWindow > 0))) {
            (velocity = 17);
            (groundWindow = (inputWindow = 0));
        }
        (height = (Math.max(0, ((height + velocity) | 0)) | 0));
        (velocity = ((height > 0) ? ((velocity - (((2 + (((c & 1) | 0))) | 0))) | 0) : 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(height, 3) | 0) + groundWindow) | 0) + (Math.imul(7, inputWindow) | 0)) | 0)))));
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
