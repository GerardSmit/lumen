function roundEven(n: number): number {
    const whole = Math.floor(n);
    return n - whole === 0.5 ? (whole % 2 === 0 ? whole : whole + 1) : Math.round(n);
}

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
        let value: number = Math.fround((Math.fround((Math.fround((((Math.imul(a, b) | 0) + c) | 0)))) * Math.fround(0.5)));
        (sum = BigInt.asIntN(64, (sum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(Math.trunc(Math.fround(roundEven(value))))) * BigInt((BigInt(((d + e) | 0)))))))));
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
