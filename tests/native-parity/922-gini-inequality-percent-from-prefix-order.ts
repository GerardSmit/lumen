const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 10, 0, 0, 1, 5, 10, 30, 5, 0, 13, 2, 0, 3, 7, 10, 14, 0, 8, 15, 15, 5, 9, 4, 3, 15, 8, 5, 1, 11, 14, 3, 0, 3, 2, 11, 11, 3, 1, 4, 13, 2, 14, 14, 1, 14, 15, 2, 15, 2, 0, 4, 8, 3, 14, 15, 12, 14, 0, 10, 1, 9, 12, 10, 14, 9, 9, 0, 3, 12, 11, 1, 12, 13, 7, 13, 2, 1, 11, 13, 2, 8, 15, 15, 6, 12, 13, 10, 10, 9, 15, 11, 14, 7, 7, 14, 8, 0, 8, 13, 8, 10, 6, 13, 9, 13, 9, 8, 2, 9, 1, 7, 3, 13, 10, 15, 9, 11, 8, 11, 5, 8, 15, 7, 8, 11, 0, 6, 2, 6, 5, 10, 13, 3, 4, 10, 13, 13, 4, 6, 0, 4, 11, 15, 4, 15, 15, 15, 9, 13, 14, 4, 9, 2, 6, 11, 8, 3, 14, 1, 5, 14, 12, 6, 8, 5, 4, 13, 7, 11, 7, 2, 12, 6, 13, 15, 7, 4, 15, 12, 4, 15, 13, 14, 6, 7, 12, 7, 12, 14, 6, 5, 14, 0, 15, 9, 3, 0, 2, 12, 5, 0, 11, 1, 1, 14, 2, 15, 14, 10, 14, 11, 6, 1, 15, 8, 9, 13, 4, 4, 2, 15, 1, 0, 1, 0, 12, 10, 2, 6, 12, 15, 6, 4, 12, 5, 9, 8, 1, 7, 15, 3, 3, 1, 14, 8, 15, 15, 3, 6, 15, 13, 2, 5, 6, 6, 14, 1, 1, 10, 2, 7, 1, 15, 15, 0, 14, 7, 6, 13, 2, 8, 4, 1, 4, 9, 15, 0, 4, 8, 10, 12, 13, 9, 14, 13, 6, 9, 0, 1, 6, 0, 2, 2, 4, 14, 3, 6, 9, 9, 0, 2, 6, 14, 7, 2, 10, 10, 14, 3, 10, 6, 5, 9, 13, 1, 7, 12, 3, 1, 10, 2, 2, 7, 4, 14, 6, 3, 0, 14, 2, 10, 6, 0, 10, 7, 0, 10, 4, 14, 13, 6, 8, 11]);

const Expected: Int32Array = new Int32Array([0, 0, 83, 66, 58, 30, 31, 36, 45, 38, 41, 42, 37, 24, 28, 34, 27, 9, 30, 14, 19, 35, 12, 32, 32, 25, 39, 17, 27, 31, 22, 27, 27, 17, 33, 45, 54, 20, 29, 55, 48, 25, 34, 33, 36, 40, 50, 27, 50, 17, 42, 50, 39, 25, 25, 43, 37, 46, 40, 22]);

function Solve(x: Int32Array): number {
    let sorted: Int32Array = new Int32Array(6);
    let total: number = 0;
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        let v: number = x[i];
        let j: number = i;
        while (((j > 0) && (sorted[((j - 1) | 0)] > v))) {
            (sorted[j] = sorted[((j - 1) | 0)]);
            (j = ((j - 1) | 0));
        }
        (sorted[j] = v);
        (total = ((total + v) | 0));
    }
    if ((total === 0)) {
        return 0;
    }
    let sum: number = 0;
    let prefix: number = 0;
    for (let j: number = 0; (j < 6); (j = ((j + 1) | 0))) {
        (sum = ((sum + (((Math.imul(j, sorted[j]) | 0) - prefix) | 0)) | 0));
        (prefix = ((prefix + sorted[j]) | 0));
    }
    return (((Math.imul(sum, 100) | 0) / ((Math.imul(6, total) | 0))) | 0);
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
