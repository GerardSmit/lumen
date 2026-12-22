const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 50, 0, 0, 8, 1, 13, 3, 3, 13, 12, 8, 10, 9, 14, 9, 1, 15, 8, 7, 4, 3, 7, 1, 15, 11, 7, 8, 1, 11, 0, 0, 6, 5, 6, 14, 2, 13, 2, 11, 7, 4, 7, 0, 0, 1, 2, 0, 4, 4, 6, 8, 3, 14, 4, 11, 10, 6, 15, 4, 15, 3, 6, 11, 14, 5, 1, 10, 2, 11, 6, 9, 15, 10, 15, 6, 7, 3, 2, 11, 3, 10, 10, 12, 7, 10, 0, 14, 0, 14, 7, 6, 6, 0, 0, 2, 3, 5, 9, 0, 14, 12, 1, 2, 8, 12, 4, 7, 7, 9, 15, 11, 9, 8, 11, 7, 14, 15, 12, 4, 14, 11, 7, 8, 15, 5, 1, 11, 6, 8, 15, 11, 15, 3, 5, 3, 5, 11, 0, 13, 0, 3, 9, 5, 7, 10, 9, 10, 1, 4, 3, 11, 10, 4, 13, 0, 9, 9, 0, 8, 2, 6, 13, 0, 12, 2, 8, 13, 3, 12, 0, 8, 6, 2, 2, 13, 15, 2, 6, 0, 12, 14, 8, 4, 12, 15, 10, 0, 11, 7, 9, 7, 1, 0, 1, 8, 10, 7, 11, 10, 5, 6, 5, 4, 15, 9, 3, 4, 11, 11, 3, 0, 12, 4, 3, 9, 4, 9, 9, 14, 9, 1, 11, 12, 14, 5, 9, 11, 14, 10, 12, 15, 1, 1, 2, 8, 8, 8, 12, 1, 13, 6, 1, 13, 6, 2, 5, 6, 10, 3, 6, 1, 4, 8, 9, 15, 14, 5, 0, 14, 3, 4, 15, 5, 7, 8, 0, 1, 12, 13, 15, 13, 2, 1, 14, 7, 7, 13, 4, 8, 9, 4, 4, 12, 9, 7, 12, 2, 10, 14, 7, 4, 9, 4, 13, 2, 15, 6, 13, 14, 3, 12, 6, 4, 9, 12, 4, 8, 10, 2, 8, 6, 2, 2, 14, 4, 8, 8, 15, 5, 15, 3, 15, 7, 0, 2, 13, 5, 3, 8, 14, 2, 6, 8, 8, 11, 1, 15, 13, 4, 14, 9, 7, 11, 8, 12, 7, 3, 10, 8, 11, 14, 7, 4, 0, 12, 5, 13, 7, 0, 0, 14, 5, 13, 5, 12, 12, 5]);

const Expected: Int32Array = new Int32Array([0, 6, 30, 44, 70, 28, 51, 12, 40, 43, 13, 35, 73, 30, 60, 28, 60, 27, 8, 18, 44, 65, 86, 28, 82, 27, 46, 28, 49, 29, 39, 31, 40, 59, 18, 69, 50, 27, 29, 71, 65, 29, 67, 41, 28, 34, 45, 77, 49, 40, 63, 55, 44, 40, 18, 56, 12, 33, 38, 52, 58, 30, 21, 50]);

function Solve(x: Int32Array): number {
    let best: number = 1024;
    let old: number = 0;
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        (old = ((old + (Math.imul((Math.imul(x[i], i) | 0), i) | 0)) | 0));
    }
    (best = old);
    let remaining: number = 0;
    let slope: number = 0;
    for (let i: number = 4; (i >= 0); (i = ((i - 1) | 0))) {
        (remaining = ((remaining + x[i]) | 0));
        (slope = ((slope + (Math.imul(i, x[i]) | 0)) | 0));
        let correction: number = (((Math.imul((Math.imul(i, i) | 0), remaining) | 0) - (Math.imul((Math.imul(2, i) | 0), slope) | 0)) | 0);
        (best = (Math.min(best, ((((old + x[5]) | 0) + correction) | 0)) | 0));
    }
    return best;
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
