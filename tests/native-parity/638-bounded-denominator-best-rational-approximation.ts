const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 17, 1, 7, 2, 1, 2, 5, 7, 16, 5, 5, 1, 2, 1, 15, 8, 3, 14, 3, 9, 11, 9, 12, 31, 21, 13, 1, 23, 7, 10, 17, 3, 16, 2, 6, 7, 1, 7, 21, 14, 10, 19, 5, 7, 4, 7, 2, 14, 2, 7, 23, 9, 12, 15, 12, 12, 17, 13, 8, 6, 15, 13, 25, 5, 6, 16, 1, 7, 17, 6, 3, 10, 13, 6, 5, 22, 3, 26, 14, 1, 20, 22, 1, 17, 4, 12, 0, 3, 4, 20, 7, 11, 17, 9, 9, 29, 22, 4, 0, 21, 9, 18, 3, 10, 13, 6, 7, 21, 17, 10, 25, 8, 5, 7, 10, 14, 28, 18, 5, 17, 5, 9, 15, 12, 13, 10, 3, 3, 28, 5, 2, 31, 1, 5, 19, 12, 6, 21, 22, 1, 24, 1, 5, 6, 22, 13, 15, 18, 12, 0, 6, 12, 6, 13, 3, 15, 8, 3, 29, 4, 11, 29, 21, 9, 22, 23, 1, 1, 15, 11, 26, 5, 3, 15, 9, 3, 27, 18, 10]);

const Expected: Int32Array = new Int32Array([1, 97, 69, 517, 1, 65, 451, 361, 621, 1, 67, 257, 225, 98, 613, 34, 225, 745, 164, 295, 69, 161, 513, 97, 100, 35, 65, 33, 548, 1, 647, 553, 131, 1, 193, 422, 361, 517, 234, 261, 549, 164, 323, 354, 993, 261, 33, 769, 107, 166, 1, 34, 65, 932, 360, 33, 43, 515, 163, 98]);

function Solve(x: Int32Array): number {
    let bestP: number = 0;
    let bestQ: number = 1;
    let best: number = 2147483647;
    for (let q: number = 1; (q <= x[2]); (q = ((q + 1) | 0))) {
        let scaled: number = (Math.imul(x[0], q) | 0);
        let p: number = ((scaled / x[1]) | 0);
        let rem: number = ((scaled % x[1]) | 0);
        if (((Math.imul(2, rem) | 0) > x[1])) {
            (p = ((p + 1) | 0));
            (rem = ((x[1] - rem) | 0));
        }
        if (((Math.imul(rem, bestQ) | 0) < (Math.imul(best, q) | 0))) {
            (best = rem);
            (bestP = p);
            (bestQ = q);
        }
    }
    return (((Math.imul(bestP, 32) | 0) + bestQ) | 0);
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
