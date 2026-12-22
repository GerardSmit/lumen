const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 0, 1, 1, 2, 8, 6, 16, 7, 10, 7, 15, 4, 11, 4, 13, 5, 7, 1, 6, 5, 8, 5, 7, 7, 9, 4, 4, 6, 8, 6, 6, 3, 4, 8, 5, 8, 15, 5, 10, 1, 2, 7, 11, 2, 3, 1, 6, 8, 8, 4, 15, 3, 4, 4, 12, 3, 4, 1, 1, 8, 2, 6, 8, 2, 6, 7, 10, 6, 15, 6, 10, 6, 1, 4, 14, 3, 11, 1, 4, 5, 5, 7, 2, 8, 10, 2, 13, 8, 14, 1, 3, 4, 0, 6, 8, 2, 2, 4, 13, 8, 16, 3, 9, 4, 4, 4, 14, 5, 16, 2, 9, 6, 12, 4, 8, 5, 11, 1, 16, 8, 13, 7, 11, 1, 6, 7, 6, 8, 13, 2, 15]);

const Expected: Int32Array = new Int32Array([1, 2, 2, 7, 4, 6, 4, 4, 3, 2, 3, 3, 4, 2, 4, 3, 2, 3, 7, 4, 2, 5, 2, 2, 4, 5, 2, 4, 2, 2, 2, 4, 2, 4, 6, 4, 2, 4, 3, 2, 3, 2, 5, 3, 6, 2, 1, 4, 2, 4, 9, 3, 2, 4, 6, 3, 5, 3, 4, 2, 6, 5, 2, 3, 6, 3]);

function Solve(x: Int32Array): number {
    let m: number = x[0];
    let num: number = 1;
    let den: number = 1;
    for (let r: number = 1; (r <= m); (r = ((r + 1) | 0))) {
        (num = (Math.imul(num, ((((m - r) | 0) + 1) | 0)) | 0));
        (den = (Math.imul(den, m) | 0));
        if (((Math.imul(16, (((den - num) | 0))) | 0) >= (Math.imul(x[1], den) | 0))) {
            return r;
        }
    }
    return ((m + 1) | 0);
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
