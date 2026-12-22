import * as _dotnetCollections from "./support/collections.ts";

const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: number = 2166136261;
    for (let offset: number = 0; (offset < input.length); (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let tileX: number = ((a + 32) | 0);
        let tileY: number = ((b + 32) | 0);
        let rise: number = ((c + 32) | 0);
        let spriteHeight: number = ((d + 32) | 0);
        let x: number = (((((Math.imul((((tileX - tileY) | 0)), 32) | 0) + 120) | 0) - e) | 0);
        let y: number = (((((((Math.imul((((tileX + tileY) | 0)), 16) | 0) - (Math.imul(4, rise) | 0)) | 0) - spriteHeight) | 0) + f) | 0);
        let depthKey: number = (((Math.imul(((((Math.imul((((tileX + tileY) | 0)), 64) | 0) + rise) | 0)), 64) | 0) + spriteHeight) | 0);
        (checksum = (Math.imul((((checksum ^ ((x) >>> 0)) >>> 0)), 16777619) >>> 0));
        (checksum = (Math.imul((((checksum ^ ((y) >>> 0)) >>> 0)), 16777619) >>> 0));
        (checksum = (Math.imul((((checksum ^ ((depthKey) >>> 0)) >>> 0)), 16777619) >>> 0));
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
    let coincident: Int32Array = new Int32Array([0, 0, 1, ((-3) | 0), 5, 0, 0, 0, 2, ((-3) | 0), 5, 4]);
    _dotnetCollections.copy(coincident, 0, input, 0, coincident.length);
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Run(input))));
    }
    console.log(String(checksum));
    return;
}

main();
