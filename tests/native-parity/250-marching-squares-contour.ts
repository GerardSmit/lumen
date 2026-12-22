const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let code: number = (((((((((a >= 0) ? 1 : 0)) | (((b >= 0) ? 2 : 0))) | 0) | (((c >= 0) ? 4 : 0))) | 0) | (((d >= 0) ? 8 : 0))) | 0);
        if (((code !== 0) && (code !== 15))) {
            let ambiguous: number = (((code === 5) || (code === 10)) ? (((((((((a + b) | 0) + c) | 0) + d) | 0) >= 0) ? 2 : 3)) : 1);
            let north: number = ((((a >= 0)) !== ((b >= 0))) ? ((((Math.imul(a, 64) | 0)) / (((a - b) | 0))) | 0) : 0);
            let east: number = ((((b >= 0)) !== ((c >= 0))) ? ((((Math.imul(b, 64) | 0)) / (((b - c) | 0))) | 0) : 0);
            let south: number = ((((c >= 0)) !== ((d >= 0))) ? ((((Math.imul(c, 64) | 0)) / (((c - d) | 0))) | 0) : 0);
            let west: number = ((((d >= 0)) !== ((a >= 0))) ? ((((Math.imul(d, 64) | 0)) / (((d - a) | 0))) | 0) : 0);
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((((((((Math.imul(code, ambiguous) | 0) + north) | 0) + (Math.imul(3, east) | 0)) | 0) + (Math.imul(5, south) | 0)) | 0) + (Math.imul(7, west) | 0)) | 0)))));
        }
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
