const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let steps: Int32Array = new Int32Array([7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767]);
    let adjust: Int32Array = new Int32Array([((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 2, 4, 6, 8]);
    let previous: number = 0;
    let index: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let nibble: number = ((a & 15) | 0);
        let step: number = steps[index];
        let diff: number = ((step >> 3) | 0);
        if (((((nibble & 4) | 0)) !== 0)) {
            (diff = ((diff + step) | 0));
        }
        if (((((nibble & 2) | 0)) !== 0)) {
            (diff = ((diff + ((step >> 1) | 0)) | 0));
        }
        if (((((nibble & 1) | 0)) !== 0)) {
            (diff = ((diff + ((step >> 2) | 0)) | 0));
        }
        (previous = Math.min(Math.max(((previous + ((((((nibble & 8) | 0)) !== 0) ? ((-diff) | 0) : diff))) | 0), ((-32768) | 0)), 32767));
        (index = Math.min(Math.max(((index + adjust[((nibble & 7) | 0)]) | 0), 0), 88));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(previous, (((b + 33) | 0))) | 0)))));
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
