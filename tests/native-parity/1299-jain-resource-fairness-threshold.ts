const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 1, 1, 1, 1, 16, 1, 1, 1, 0, 12, 0, 0, 0, 1, 4, 0, 0, 0, 1, 5, 6, 14, 13, 1, 11, 7, 7, 13, 9, 0, 11, 2, 4, 0, 12, 6, 0, 3, 7, 10, 8, 2, 14, 7, 4, 8, 4, 4, 3, 10, 1, 1, 7, 14, 6, 14, 12, 0, 8, 14, 12, 1, 12, 5, 2, 9, 4, 10, 11, 5, 4, 11, 5, 4, 0, 8, 9, 2, 3, 2, 2, 8, 5, 2, 8, 14, 12, 5, 12, 1, 7, 7, 3, 8, 10, 2, 12, 8, 8, 13, 3, 8, 6, 13, 2, 5, 4, 10, 2, 7, 13, 4, 9, 4, 9, 2, 10, 11, 14, 1, 6, 0, 14, 5, 12, 10, 4, 7, 14, 10, 1, 0, 6, 11, 9, 6, 3, 0, 3, 2, 7, 3, 2, 2, 13, 2, 5, 0, 12, 13, 10, 14, 2, 8, 1, 9, 3, 7, 9, 8, 7, 9, 4, 13, 1, 1, 3, 7, 8, 5, 12, 10, 11, 14, 9, 6, 8, 12, 10, 5, 7, 1, 13, 10, 1, 13, 14, 13, 7, 3, 13, 13, 1, 7, 13, 13, 13, 10, 8, 11, 0, 9, 13, 10, 0, 10, 12, 5, 14, 6, 2, 5, 6, 7, 3, 7, 7, 6, 14, 0, 2, 13, 7, 5, 13, 3, 2, 12, 4, 8, 11, 1, 5, 2, 14, 8, 9, 10, 13, 8, 3, 4, 6, 9, 4, 12, 12, 13, 8, 9, 5, 4, 13, 3, 7, 11, 6, 9, 12, 4, 4, 14, 2, 12, 5, 5, 7, 13, 3, 8, 0, 2, 0, 14, 6, 7, 12, 9, 13, 11, 5, 8, 7, 4, 2, 13, 3, 11, 3, 2, 9, 1, 2, 12, 6, 2, 2, 1, 13, 0, 1, 6, 10, 5, 6, 13, 7, 6, 4, 13, 3, 13, 11, 14, 12]);

const Expected: Int32Array = new Int32Array([0, 0, 0, 0, ((-1) | 0), 1, 1, ((-1) | 0), 1, 1, 1, 1, ((-1) | 0), 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), 1, 1, 1, 1, 1, 1, 1, 1, ((-1) | 0), 1, 1, 1, 1, 1, ((-1) | 0), 1, ((-1) | 0), 1, 1, 1, 1, 1, 1, 1, ((-1) | 0), 1, 1, 1, 1, 1, 1, 1, 1]);

function Solve(x: Int32Array): number {
    let total: number = 0;
    let norm: number = 0;
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (total = ((total + x[i]) | 0));
        (norm = ((norm + (Math.imul(x[i], x[i]) | 0)) | 0));
    }
    if ((norm === 0)) {
        return 0;
    }
    return (Math.sign((((Math.imul((Math.imul(4, total) | 0), total) | 0) - (Math.imul(x[4], norm) | 0)) | 0)) | 0);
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
