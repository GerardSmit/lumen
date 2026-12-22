const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 0, 1, 4, 9, 3, 4, 9, 4, 4, 9, 5, 4, 9, 17, 11, 19, 19, 3, 29, 16, 4, 12, 12, 9, 6, 0, 3, 6, 2, 11, 12, 11, 11, 7, 8, 10, 15, 5, 8, 21, 12, 13, 9, 4, 5, 11, 16, 15, 0, 0, 1, 5, 12, 4, 14, 10, 8, 8, 3, 15, 15, 3, 11, 3, 0, 1, 9, 19, 6, 24, 7, 3, 10, 15, 14, 13, 16, 3, 1, 8, 5, 7, 1, 10, 0, 5, 9, 26, 19, 6, 14, 12, 2, 12, 6, 15, 2, 16, 9, 29, 7, 8, 17, 17, 15, 17, 3, 14, 2, 12, 15, 16, 9, 10, 21, 17, 7, 18, 14, 4, 18, 2, 9, 6, 9, 9, 11, 10, 6, 11, 17, 15, 3, 19, 13, 4, 19, 15, 5, 16, 8, 25, 19, 2, 12, 14, 3, 27, 6, 14, 6, 11, 7, 17, 11, 12, 18, 1, 5, 18, 18, 14, 10, 9, 11, 21, 4, 3, 2, 16, 1, 4, 0, 3, 9, 8, 15, 21, 11, 5, 2, 17, 14, 21, 17, 6, 28, 17, 6, 1, 3, 8, 28]);

const Expected: Int32Array = new Int32Array([0, 2, 6, 0, 2, 9, 9, 0, 1, 0, 2, 0, 11, 12, 7, 8, 0, 0, 0, 1, 2, 0, 0, 3, 3, 0, 0, 3, 0, 13, 2, 0, 0, 21, 14, 2, 0, 12, 18, 7, 8, 1, 0, 6, 0, 1, 1, 0, 5, 17, 2, 9, 15, 3, 2, 16, 0, 0, 0, 10, 0, 4, 22, 0, 10]);

function Solve(x: Int32Array): number {
    let increment: number = ((x[0] % x[1]) | 0);
    return ((x[2] > 0) ? (((Math.imul((((x[2] - 1) | 0)), increment) | 0) / x[1]) | 0) : 0);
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
