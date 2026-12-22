const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: number = 2166136261;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let positionX: number = (((Math.imul(8, a) | 0) + d) | 0);
        let positionY: number = (((Math.imul(8, b) | 0) + e) | 0);
        let positionZ: number = (((Math.imul(8, c) | 0) + f) | 0);
        let x: number = (((((((positionX + (((positionX < 0) ? ((-4) | 0) : 4))) | 0)) / 8) | 0) + 64) | 0);
        let y: number = (((((((positionY + (((positionY < 0) ? ((-4) | 0) : 4))) | 0)) / 8) | 0) + 64) | 0);
        let z: number = (((((((positionZ + (((positionZ < 0) ? ((-4) | 0) : 4))) | 0)) / 8) | 0) + 64) | 0);
        let key: number = (((((Math.imul(((((Math.imul(x, 128) | 0) + y) | 0)), 128) | 0) + z) | 0)) >>> 0);
        (checksum = (Math.imul((((checksum ^ key) >>> 0)), 16777619) >>> 0));
        (checksum = (Math.imul((((checksum ^ (i >>> 0)) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(checksum);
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
