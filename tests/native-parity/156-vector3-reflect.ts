import * as numerics from "./support/numerics.ts";

function roundEven(n: number): number {
    const whole = Math.floor(n);
    return n - whole === 0.5 ? (whole % 2 === 0 ? whole : whole + 1) : Math.round(n);
}

const Records: number = 4101;

const Repetitions: number = 64;

function Scan(input: Float32Array): bigint {
    let sum: number = 2166136261;
    for (let i: number = 0; (i < input.length); (i = ((i + 6) | 0))) {
        let a: number = input[i];
        let b: number = input[((i + 1) | 0)];
        let c: number = input[((i + 2) | 0)];
        let second: number = ((((((input[((i + 4) | 0)] | 0) & 1) | 0)) === 0) ? Math.fround(0.8) : Math.fround((-Math.fround(0.8))));
        let normal: numerics.Vector3 = ((value1: number) => { if ((value1 === 0)) return ([Math.fround(0.6), second, Math.fround(0)] as numerics.Vector3); if ((value1 === 1)) return ([Math.fround(0), Math.fround(0.6), second] as numerics.Vector3); if (true) return ([second, Math.fround(0), Math.fround(0.6)] as numerics.Vector3); throw new Error("Switch expression has no matching arm"); })((((((((input[((i + 3) | 0)] | 0) + 32) | 0)) % 3) | 0)));
        let reflected: numerics.Vector3 = numerics.reflect(([a, b, c] as numerics.Vector3), normal);
        (sum = Mix(sum, reflected[0]));
        (sum = Mix(sum, reflected[1]));
        (sum = Mix(sum, reflected[2]));
    }
    return BigInt(sum);
}

function Mix(hash: number, component: number): number {
    return (Math.imul((((hash ^ ((Math.fround(roundEven(Math.fround((component * Math.fround(25))))) | 0) >>> 0)) >>> 0)), 16777619) >>> 0);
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
