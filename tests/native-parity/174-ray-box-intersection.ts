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
        let origin: numerics.Vector3 = ([Math.fround(a), Math.fround(b), Math.fround(c)] as numerics.Vector3);
        let min: numerics.Vector3 = ([Math.fround(d), Math.fround(e), Math.fround(f)] as numerics.Vector3);
        let max: numerics.Vector3 = numerics.vectorBinary(min, ([Math.fround(8), Math.fround(12), Math.fround(4)] as numerics.Vector3), "\u002B");
        let inverseDirection: numerics.Vector3 = ([Math.fround(1), Math.fround(((-1) | 0)), Math.fround(2)] as numerics.Vector3);
        let near: numerics.Vector3 = numerics.vectorMin(numerics.vectorBinary((numerics.vectorBinary(min, origin, "-")), inverseDirection, "*"), numerics.vectorBinary((numerics.vectorBinary(max, origin, "-")), inverseDirection, "*"));
        let far: numerics.Vector3 = numerics.vectorMax(numerics.vectorBinary((numerics.vectorBinary(min, origin, "-")), inverseDirection, "*"), numerics.vectorBinary((numerics.vectorBinary(max, origin, "-")), inverseDirection, "*"));
        let enter: number = Math.fround(Math.max(Math.fround(0), Math.fround(Math.max(near[0], Math.fround(Math.max(near[1], near[2]))))));
        let exit: number = Math.fround(Math.min(far[0], Math.fround(Math.min(far[1], far[2]))));
        if ((enter <= exit)) {
            (sum = BigInt.asIntN(64, (sum + BigInt(((((i + (enter | 0)) | 0) + 1) | 0)))));
        }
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
