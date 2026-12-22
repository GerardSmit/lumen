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
        let x: number = ((a & 15) | 0);
        let y: number = ((b & 15) | 0);
        let sx: number = (((Math.imul((Math.imul(x, x) | 0), (((48 - (Math.imul(2, x) | 0)) | 0))) | 0) / 16) | 0);
        let sy: number = (((Math.imul((Math.imul(y, y) | 0), (((48 - (Math.imul(2, y) | 0)) | 0))) | 0) / 16) | 0);
        let northWest: number = (((((c & 1) | 0)) === 0) ? ((x + y) | 0) : ((x - y) | 0));
        let northEast: number = (((((d & 1) | 0)) === 0) ? ((((16 - x) | 0) + y) | 0) : ((((x - 16) | 0) + y) | 0));
        let southWest: number = (((((e & 1) | 0)) === 0) ? ((((x + 16) | 0) - y) | 0) : ((((x - 16) | 0) + y) | 0));
        let southEast: number = (((((f & 1) | 0)) === 0) ? ((((32 - x) | 0) - y) | 0) : ((y - x) | 0));
        let north: number = (((Math.imul((((256 - sx) | 0)), northWest) | 0) + (Math.imul(sx, northEast) | 0)) | 0);
        let south: number = (((Math.imul((((256 - sx) | 0)), southWest) | 0) + (Math.imul(sx, southEast) | 0)) | 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt(((((((Math.imul((((256 - sy) | 0)), north) | 0) + (Math.imul(sy, south) | 0)) | 0)) / 256) | 0)))));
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
