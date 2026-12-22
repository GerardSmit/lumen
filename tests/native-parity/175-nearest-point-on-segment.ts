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
        let start: numerics.Vector2 = ([Math.fround(a), Math.fround(b)] as numerics.Vector2);
        let point: numerics.Vector2 = ([Math.fround(c), Math.fround(d)] as numerics.Vector2);
        let direction: numerics.Vector2 = ([Math.fround(8), Math.fround(8)] as numerics.Vector2);
        let t: number = Math.min(Math.max(Math.fround((numerics.dot(numerics.vectorBinary(point, start, "-"), direction) / numerics.dot(direction, direction))), Math.fround(0)), Math.fround(1));
        let closest: numerics.Vector2 = numerics.vectorBinary(start, numerics.vectorBinary(t, direction, "*"), "\u002B");
        (sum = BigInt.asIntN(64, (sum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(Math.trunc((Math.fround((Math.fround(2) * closest[0])))))) * BigInt(e))) + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(Math.trunc((Math.fround((Math.fround(2) * closest[1])))))) * BigInt(f))))))));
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
