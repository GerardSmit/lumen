const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 2, 0, 4, 0, 6, 0, 9, 0, 10, 0, 12, 0, 16, 0, 21, 1, 2, 1, 4, 1, 6, 1, 9, 1, 10, 1, 12, 1, 16, 1, 21, 7, 2, 7, 4, 7, 6, 7, 9, 7, 10, 7, 12, 7, 16, 7, 21, 10, 2, 10, 4, 10, 6, 10, 9, 10, 10, 10, 12, 10, 16, 10, 21, 35, 2, 35, 4, 35, 6, 35, 9, 35, 10, 35, 12, 35, 16, 35, 21, 64, 2, 64, 4, 64, 6, 64, 9, 64, 10, 64, 12, 64, 16, 64, 21, 56, 33, 46, 8, 56, 29, 49, 15, 30, 27, 86, 29, 75, 8, 35, 11, 39, 22, 70, 20, 61, 20, 49, 31, 26, 4, 35, 12, 32, 5, 32, 18, 57, 13, 42, 21, 14, 25, 28, 38, 36, 26, 14, 38, 30, 10, 50, 39, 41, 3, 8, 27, 16, 30, 81, 12, 73, 14, 80, 16, 7, 38, 7, 26, 66, 35, 44, 36, 38, 10, 37, 9, 39, 4, 24, 5, 95, 29, 89, 32, 69, 25, 67, 30, 74, 25, 83, 29, 57, 33, 86, 7, 4, 28, 36, 37, 40, 21, 63, 28, 22, 17, 54, 10]);

const Expected: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 2, 2, 1, 1, 2, 1, 1, 8, 4, 4, 2, 2, 4, 2, 1, 32, 16, 15, 7, 8, 15, 8, 5, 63, 31, 30, 15, 14, 30, 15, 10, 5, 14, 1, 10, 4, 2, 23, 3, 3, 16, 14, 1, 11, 15, 7, 7, 4, 6, 1, 1, 2, 0, 7, 3, 18, 0, 3, 39, 11, 19, 0, 0, 10, 9, 8, 8, 17, 4, 3, 17, 7, 15, 8, 2, 5, 13, 0, 0, 5, 10, 1, 12]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let radix: number = x[1];
    let minimum: number = 1024;
    for (let p: number = 2; (p <= radix); (p = ((p + 1) | 0))) {
        if ((((radix % p) | 0) !== 0)) {
            continue;
        }
        let exponent: number = 0;
        do {
            (exponent = ((exponent + 1) | 0));
            (radix = ((radix / p) | 0));
        }
        while ((((radix % p) | 0) === 0));
        let factors: number = 0;
        for (let i: number = ((n / p) | 0); (i > 0); (i = ((i / p) | 0))) {
            (factors = ((factors + i) | 0));
        }
        (minimum = (Math.min(minimum, ((factors / exponent) | 0)) | 0));
    }
    return minimum;
}

function main(): void {
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < Expected.length); (i = ((i + 1) | 0))) {
            let result: number = Solve(Inputs.subarray((Math.imul(i, Width) | 0), ((Math.imul(i, Width) | 0) + Width)));
            if ((result !== Expected[i])) {
                console.error(("" + "Fixture " + String(i) + " expected " + String(Expected[i]) + " but got " + String(result) + "."));
                throw new Error("Main returned " + 1);
            }
            (checksum = (Math.imul((((checksum ^ (result >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
