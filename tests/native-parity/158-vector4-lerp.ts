import * as numerics from "./support/numerics.ts";

const Records: number = 4101;

const Repetitions: number = 64;

function Scan(input: Float32Array): bigint {
    let sum: number = 2166136261;
    for (let i: number = 0; (i < input.length); (i = ((i + 8) | 0))) {
        let a: number = input[i];
        let b: number = input[((i + 1) | 0)];
        let c: number = input[((i + 2) | 0)];
        let d: number = input[((i + 3) | 0)];
        let e: number = input[((i + 4) | 0)];
        let f: number = input[((i + 5) | 0)];
        let t: number = Math.fround((Math.fround((Math.fround(((((i / 8) | 0) % 5) | 0)))) / Math.fround(4)));
        let p: numerics.Vector4 = numerics.vectorLerp(([a, b, c, d] as numerics.Vector4), ([e, f, input[((i + 6) | 0)], input[((i + 7) | 0)]] as numerics.Vector4), t);
        (sum = (Math.imul((((sum ^ (((Math.fround((Math.fround(4) * p[0]))) | 0) >>> 0)) >>> 0)), 16777619) >>> 0));
        (sum = (Math.imul((((sum ^ (((Math.fround((Math.fround(4) * p[1]))) | 0) >>> 0)) >>> 0)), 16777619) >>> 0));
        (sum = (Math.imul((((sum ^ (((Math.fround((Math.fround(4) * p[2]))) | 0) >>> 0)) >>> 0)), 16777619) >>> 0));
        (sum = (Math.imul((((sum ^ (((Math.fround((Math.fround(4) * p[3]))) | 0) >>> 0)) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(sum);
}

function main(): void {
    let input: Float32Array = new Float32Array((Math.imul(Records, 8) | 0));
    let state: number = 1987;
    for (let i: number = 0; (i < input.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (input[i] = Math.fround(((((((state >>> 26) >>> 0)) | 0) - 32) | 0)));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Scan(input))));
    }
    console.log(String(checksum));
    return;
}

main();
