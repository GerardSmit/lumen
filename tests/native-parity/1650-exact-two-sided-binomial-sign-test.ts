const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 0, 1, 1, 2, 0, 2, 1, 2, 2, 3, 0, 3, 1, 3, 2, 3, 3, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7, 8, 0, 8, 1, 8, 2, 8, 3, 8, 4, 8, 5, 8, 6, 8, 7, 8, 8, 9, 0, 9, 1, 9, 2, 9, 3, 9, 4, 9, 5, 9, 6, 9, 7, 9, 8, 9, 9, 10, 0, 10, 1, 10, 2, 10, 3, 10, 4, 10, 5, 10, 6, 10, 7, 10, 8, 10, 9, 10, 10, 11, 0, 11, 1, 11, 2, 11, 3, 11, 4, 11, 5, 11, 6, 11, 7, 11, 8, 11, 9, 11, 10, 11, 11, 12, 0, 12, 1, 12, 2, 12, 3, 12, 4, 12, 5, 12, 6, 12, 7, 12, 8, 12, 9, 12, 10, 12, 11, 12, 12]);

const Expected: Int32Array = new Int32Array([1000, 1000, 500, 1000, 500, 250, 1000, 1000, 250, 125, 625, 1000, 625, 125, 62, 375, 1000, 1000, 375, 62, 31, 218, 687, 1000, 687, 218, 31, 15, 125, 453, 1000, 1000, 453, 125, 15, 7, 70, 289, 726, 1000, 726, 289, 70, 7, 3, 39, 179, 507, 1000, 1000, 507, 179, 39, 3, 1, 21, 109, 343, 753, 1000, 753, 343, 109, 21, 1, 0, 11, 65, 226, 548, 1000, 1000, 548, 226, 65, 11, 0, 0, 6, 38, 145, 387, 774, 1000, 774, 387, 145, 38, 6, 0]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let lim: number = (Math.min(x[1], ((n - x[1]) | 0)) | 0);
    let term: number = 1;
    let total: number = 1;
    for (let j: number = 1; (j <= lim); (j = ((j + 1) | 0))) {
        (term = (((Math.imul(term, (((((n - j) | 0) + 1) | 0))) | 0) / j) | 0));
        (total = ((total + term) | 0));
    }
    return (Math.min(1000, (((Math.imul(2000, total) | 0) / (((1 << n) | 0))) | 0)) | 0);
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
