const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 3, 7, 10, 12, 12, 2, 3, 1, 1, 9, 0, 9, 0, 5, 15, 14, 8, 0, 11, 9, 0, 8, 6, 10, 3, 6, 9, 0, 7, 11, 9, 2, 4, 5, 15, 14, 13, 15, 10, 4, 5, 11, 4, 1, 12, 12, 10, 15, 12, 15, 5, 7, 5, 14, 6, 12, 4, 7, 10, 1, 10, 4, 5, 10, 2, 8, 5, 5, 5, 1, 13, 0, 5, 15, 0, 3, 13, 11, 8, 8, 10, 2, 14, 7, 11, 5, 0, 1, 3, 14, 13, 8, 15, 13, 1, 1, 13, 9, 4, 10, 12, 5, 9, 9, 7, 15, 9, 8, 12, 7, 4, 0, 8, 14, 5, 13, 12, 12, 3, 1, 1, 8, 10, 11, 15, 12, 8, 13, 4, 11, 4, 12, 6, 15, 8, 14, 12, 4, 11, 13, 10, 15, 12, 14, 8, 13, 7, 1, 1, 12, 3, 1, 11, 1, 7, 10, 14, 0, 4, 11, 9, 12, 0, 8, 6, 3, 9, 12, 13, 0, 10, 14, 0, 9, 6, 7, 2, 10, 10, 15, 15, 3, 15, 11, 2, 0, 14, 5, 3, 12, 14, 3, 15, 6, 0, 3, 8, 11, 10, 7, 11, 0, 1, 12, 6, 5, 15, 10, 14, 10, 11, 1, 13, 8, 2, 0, 15, 11, 0, 1, 7, 1, 7, 5, 15, 14, 6, 2, 1, 2, 12, 10, 9, 7, 9, 10, 6, 9, 6, 10, 8, 13, 12, 4, 1, 8, 9, 15, 4, 6, 14, 7, 8, 14, 9, 4, 12, 11, 4, 1, 8, 1, 8, 11, 12, 12, 14, 10, 11, 10, 10, 7, 2, 13, 0, 7, 11, 2, 4, 10, 3, 15, 1, 10, 2, 5, 10, 15, 3, 14, 1, 11, 4, 3, 10, 12, 5, 0, 5]);

const Expected: Int32Array = new Int32Array([0, 12, 28, 5, 115, 10, 24, 25, 166, 24, 112, 91, 30, 14, 13, 15, 11, 23, 3, 109, 10, 54, 66, 14, 51, 11, 108, 99, 83, 164, 50, 13, 74, 104, 40, 9, 20, 53, 5, 39, 11, 12, 59, 18, 11, 7, 79, 21, 49, 95, 15, 49, 75, 12, 137, 69, 4, 85, 20, 69, 48]);

function Solve(x: Int32Array): number {
    let total: number = x[0];
    let lo: number = 0;
    let hi: number = total;
    while ((lo < hi)) {
        let m: number = (((((lo + hi) | 0)) / 2) | 0);
        if (((((Math.imul((Math.imul(x[1], m) | 0), m) | 0) + x[3]) | 0) < (((Math.imul(x[2], (((total - m) | 0))) | 0) + x[4]) | 0))) {
            (lo = ((m + 1) | 0));
        }
        else {
            (hi = m);
        }
    }
    let best: number = (Math.max((((Math.imul((Math.imul(x[1], lo) | 0), lo) | 0) + x[3]) | 0), (((Math.imul(x[2], (((total - lo) | 0))) | 0) + x[4]) | 0)) | 0);
    if ((lo > 0)) {
        let m: number = ((lo - 1) | 0);
        (best = (Math.min(best, (Math.max((((Math.imul((Math.imul(x[1], m) | 0), m) | 0) + x[3]) | 0), (((Math.imul(x[2], (((total - m) | 0))) | 0) + x[4]) | 0)) | 0)) | 0));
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
