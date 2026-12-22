const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let width: number = ((17 + (((f & 7) | 0))) | 0);
        let coordinate: number = (((Math.imul(11, a) | 0) + b) | 0);
        let period: number = (Math.imul(2, width) | 0);
        let address: number = ((coordinate % period) | 0);
        if ((address < 0)) {
            (address = ((address + period) | 0));
        }
        if ((address >= width)) {
            (address = ((((period - address) | 0) - 1) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((address + 1) | 0)), (((d + 64) | 0))) | 0)))));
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
