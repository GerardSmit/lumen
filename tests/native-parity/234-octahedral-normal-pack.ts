const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let x: number = ((i === 0) ? 0 : a);
        let y: number = ((i === 0) ? 0 : b);
        let z: number = ((i === 0) ? 0 : c);
        let norm: number = (Math.max(1, (((((Math.abs(x) | 0) + (Math.abs(y) | 0)) | 0) + (Math.abs(z) | 0)) | 0)) | 0);
        let px: number = (((Math.imul(x, 127) | 0) / norm) | 0);
        let py: number = (((Math.imul(y, 127) | 0) / norm) | 0);
        if ((z < 0)) {
            let foldedX: number = (Math.imul((((127 - (Math.abs(py) | 0)) | 0)), (((px < 0) ? ((-1) | 0) : 1))) | 0);
            (py = (Math.imul((((127 - (Math.abs(px) | 0)) | 0)), (((py < 0) ? ((-1) | 0) : 1))) | 0));
            (px = foldedX);
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(((((((Math.imul((((px + 127) | 0)), 256) | 0) + py) | 0) + 127) | 0)), (((d + 33) | 0))) | 0)))));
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
