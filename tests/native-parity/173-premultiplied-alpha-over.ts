import * as numerics from "./support/numerics.ts";

const Records: number = 4101;

const Repetitions: number = 64;

function Scan(input: Int32Array): bigint {
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < input.length); (i = ((i + 6) | 0))) {
        let a: number = input[i];
        let b: number = input[((i + 1) | 0)];
        let c: number = input[((i + 2) | 0)];
        let d: number = input[((i + 3) | 0)];
        let e: number = input[((i + 4) | 0)];
        let f: number = input[((i + 5) | 0)];
        let alpha: number = Math.fround((Math.fround((((f + 32) | 0))) / Math.fround(64)));
        let foreground: numerics.Vector3 = numerics.vectorBinary(([Math.fround(((a + 32) | 0)), Math.fround(((b + 32) | 0)), Math.fround(((c + 32) | 0))] as numerics.Vector3), alpha, "*");
        let background: numerics.Vector3 = numerics.vectorBinary(([Math.fround(((d + 32) | 0)), Math.fround(((e + 32) | 0)), Math.fround(((a + 32) | 0))] as numerics.Vector3), Math.fround(0.5), "*");
        let color: numerics.Vector3 = numerics.vectorBinary(foreground, numerics.vectorBinary(background, (Math.fround((Math.fround(1) - alpha))), "*"), "\u002B");
        (sum = BigInt.asIntN(64, (sum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(Math.trunc((Math.fround((Math.fround(128) * color[0])))))) + BigInt.asIntN(64, (3n * BigInt.asIntN(64, BigInt(Math.trunc((Math.fround((Math.fround(128) * color[1])))))))))) + BigInt.asIntN(64, (7n * BigInt.asIntN(64, BigInt(Math.trunc((Math.fround((Math.fround(128) * color[2])))))))))))));
    }
    return sum;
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
        (checksum = BigInt.asIntN(64, (checksum + Scan(input))));
    }
    console.log(String(checksum));
    return;
}

main();
