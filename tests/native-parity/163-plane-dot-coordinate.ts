import * as numerics from "./support/numerics.ts";

const Records: number = 4101;

const Repetitions: number = 64;

function Scan(input: Float32Array): bigint {
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < input.length); (i = ((i + 6) | 0))) {
        let a: number = input[i];
        let b: number = input[((i + 1) | 0)];
        let c: number = input[((i + 2) | 0)];
        let d: number = input[((i + 3) | 0)];
        let e: number = input[((i + 4) | 0)];
        let f: number = input[((i + 5) | 0)];
        let plane: numerics.Plane = ([a, b, c, d] as numerics.Plane);
        (sum = BigInt.asIntN(64, (sum + BigInt.asIntN(64, BigInt(Math.trunc(numerics.planeDotCoordinate(plane, ([e, f, a] as numerics.Vector3))))))));
    }
    return sum;
}

function main(): void {
    let input: Float32Array = new Float32Array((Math.imul(Records, 6) | 0));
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
