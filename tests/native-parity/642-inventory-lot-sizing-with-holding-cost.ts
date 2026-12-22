const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 0, 1, 1, 1, 1, 100, 2, 1, 7, 4, 8, 11, 12, 9, 7, 3, 13, 6, 3, 7, 12, 5, 10, 6, 15, 1, 14, 14, 12, 4, 10, 1, 7, 13, 10, 15, 14, 2, 5, 12, 7, 7, 14, 9, 2, 8, 10, 13, 10, 15, 14, 12, 1, 9, 3, 15, 3, 8, 3, 7, 13, 5, 3, 5, 14, 15, 9, 1, 9, 9, 6, 5, 10, 4, 6, 9, 10, 1, 15, 14, 6, 15, 8, 5, 5, 1, 8, 7, 9, 11, 6, 11, 2, 6, 6, 2, 10, 8, 6, 14, 11, 15, 15, 7, 8, 12, 6, 6, 3, 10, 4, 10, 7, 3, 5, 9, 4, 7, 14, 11, 6, 8, 5, 14, 4, 9, 13, 14, 2, 1, 3, 10, 7, 3, 8, 1, 2, 5, 6, 3, 6, 6, 5, 9, 10, 9, 3, 3, 2, 13, 14, 9, 4, 13, 12, 12, 6, 4, 15, 15, 8, 6, 1, 3, 5, 13, 2, 6, 8, 14, 15, 10, 11, 15, 4, 1, 14, 7, 6, 8, 7, 13, 14, 15, 9, 3, 5, 10, 7, 11, 14, 1, 3, 15, 6, 10, 6, 15, 1, 10, 11, 7, 10, 2, 3, 14, 3, 10, 13, 1, 11, 7, 4, 7, 10, 3, 12, 12, 11, 3, 11, 5, 4, 12, 10, 11, 11, 3, 5, 9, 15, 12, 9, 12, 10, 8, 2, 10, 14, 4, 12, 15, 5, 9, 9, 5, 10, 7, 8, 6, 7, 14, 8, 2, 14, 10, 12, 10, 10, 14, 1, 7, 2, 6, 4, 8, 14, 10, 15, 13, 1]);

const Expected: Int32Array = new Int32Array([4, 110, 35, 51, 65, 40, 78, 78, 56, 58, 100, 59, 61, 70, 47, 56, 59, 37, 59, 33, 77, 88, 40, 55, 60, 58, 40, 32, 36, 62, 56, 78, 68, 47, 80, 44, 62, 63, 82, 54, 66, 58, 60, 40, 74, 67, 70, 75, 68, 58, 58, 70, 50, 41, 56]);

function Solve(x: Int32Array): number {
    let plan: Int32Array = new Int32Array(5);
    (plan[0] = 0);
    for (let end: number = 1; (end <= 4); (end = ((end + 1) | 0))) {
        let best: number = 1024;
        let demand: number = 0;
        let holding: number = 0;
        for (let start: number = ((end - 1) | 0); (start >= 0); (start = ((start - 1) | 0))) {
            (holding = ((holding + demand) | 0));
            (demand = ((demand + x[start]) | 0));
            (best = (Math.min(best, ((((((plan[start] + x[4]) | 0) + holding) | 0) + demand) | 0)) | 0));
        }
        (plan[end] = best);
    }
    return plan[4];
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
