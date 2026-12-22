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
        let dryLeft: number = (Math.imul(((((Math.imul(a, 4) | 0) + b) | 0)), 101) | 0);
        let dryRight: number = (Math.imul(((((Math.imul(c, 4) | 0) + d) | 0)), 101) | 0);
        let auxLeft: number = (Math.imul(((((Math.imul(e, 3) | 0) + c) | 0)), 133) | 0);
        let auxRight: number = (Math.imul(((((Math.imul(f, 3) | 0) + a) | 0)), 133) | 0);
        let center: number = (Math.imul((((b + d) | 0)), 71) | 0);
        let left: number = Math.min(Math.max(((((dryLeft + auxLeft) | 0) + center) | 0), ((-16384) | 0)), 16383);
        let right: number = Math.min(Math.max(((((dryRight + auxRight) | 0) + center) | 0), ((-16384) | 0)), 16383);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt(left) + BigInt.asIntN(64, (3n * BigInt(right))))))));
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
