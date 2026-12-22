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
        let min: numerics.Vector3 = numerics.vectorMin(([a, b, c] as numerics.Vector3), ([d, e, f] as numerics.Vector3));
        let max: numerics.Vector3 = numerics.vectorMax(([a, b, c] as numerics.Vector3), ([d, e, f] as numerics.Vector3));
        let p: numerics.Vector3 = ([c, a, e] as numerics.Vector3);
        if (((((((p[0] >= min[0]) && (p[0] <= max[0])) && (p[1] >= min[1])) && (p[1] <= max[1])) && (p[2] >= min[2])) && (p[2] <= max[2]))) {
            (sum = BigInt.asIntN(64, (sum + BigInt(((i + 1) | 0)))));
        }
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
