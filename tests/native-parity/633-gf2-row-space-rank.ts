const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 1, 2, 4, 8, 16, 32, 63, 63, 63, 63, 63, 63, 16, 3, 7, 1, 7, 16, 4, 34, 52, 47, 47, 58, 48, 28, 37, 24, 59, 29, 8, 55, 44, 10, 11, 29, 47, 59, 18, 0, 55, 6, 18, 33, 5, 17, 32, 44, 49, 11, 48, 60, 46, 21, 23, 8, 33, 28, 53, 16, 62, 19, 41, 47, 57, 35, 2, 47, 19, 27, 45, 51, 22, 46, 42, 39, 59, 23, 42, 37, 24, 13, 52, 11, 46, 57, 38, 46, 16, 56, 25, 51, 21, 7, 8, 63, 39, 14, 46, 60, 20, 42, 34, 8, 38, 7, 35, 54, 12, 34, 57, 32, 45, 53, 53, 48, 27, 8, 17, 44, 9, 44, 27, 54, 56, 46, 38, 26, 39, 56, 20, 10, 5, 38, 49, 20, 15, 34, 24, 26, 43, 10, 21, 54, 21, 5, 14, 23, 7, 29, 26, 14, 60, 20, 62, 9, 41, 36, 25, 45, 47, 8, 1, 48, 35, 32, 2, 3, 16, 63, 47, 36, 2, 20, 58, 40, 10, 40, 18, 55, 8, 17, 38, 25, 28, 12, 8, 37, 59, 1, 0, 7, 36, 3, 0, 1, 31, 53, 45, 61, 10, 3, 3, 21, 25, 44, 25, 19, 31, 53, 19, 38, 35, 62, 50, 8, 52, 63, 55, 3, 60, 12, 5, 19, 42, 39, 2, 3, 34, 19, 12, 20, 61, 25, 42, 9, 0, 6, 29, 49, 27, 12, 16, 58, 7, 47, 57, 35, 33, 13, 42, 26, 24, 22, 48, 46, 17, 59, 10, 1, 8, 18, 10, 18, 44, 55, 55, 3, 20, 14, 12, 23, 5, 30, 62, 0, 37, 28, 45, 48, 3, 25, 59, 35, 5, 51, 6, 10, 20, 28, 39, 49, 43, 60, 3, 34, 50, 54, 39, 5, 32, 7, 51, 38, 30, 22, 7, 1, 38, 42, 13, 53, 2, 36, 50, 23, 35, 44, 28, 2, 0, 51, 31, 43, 43, 16, 23, 44, 2, 59, 6, 14, 32, 59, 22, 17, 16, 37, 54, 59, 16, 29]);

const Expected: Int32Array = new Int32Array([0, 6, 1, 4, 5, 6, 6, 4, 6, 5, 5, 6, 5, 6, 5, 5, 5, 6, 6, 5, 5, 6, 5, 6, 5, 5, 5, 6, 4, 5, 4, 5, 5, 5, 5, 4, 6, 4, 6, 5, 4, 5, 5, 6, 4, 5, 4, 6, 6, 6, 5, 6, 5, 6, 5, 4, 6, 4]);

function Solve(x: Int32Array): number {
    let basis: Int32Array = new Int32Array(6);
    for (let j: number = 0; (j < 6); (j = ((j + 1) | 0))) {
        (basis[j] = 0);
    }
    let rank: number = 0;
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        let row: number = x[i];
        for (let j: number = 5; ((j >= 0) && (row !== 0)); (j = ((j - 1) | 0))) {
            if (((((row & (((1 << j) | 0))) | 0)) === 0)) {
                continue;
            }
            if ((basis[j] !== 0)) {
                (row = ((row ^ basis[j]) | 0));
            }
            else {
                (basis[j] = row);
                (rank = ((rank + 1) | 0));
                break;
            }
        }
    }
    return rank;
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
