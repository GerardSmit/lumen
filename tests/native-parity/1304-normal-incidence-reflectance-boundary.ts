const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 0, 1, 3, 4, 3, 1, 4, 1, 7, 9, 7, 1, 8, 4, 2, 12, 2, 5, 3, 11, 10, 3, 3, 14, 14, 2, 7, 13, 1, 11, 14, 14, 14, 7, 14, 9, 16, 11, 9, 10, 5, 11, 10, 8, 13, 0, 7, 13, 7, 9, 13, 11, 10, 4, 6, 3, 13, 2, 9, 5, 11, 7, 12, 13, 13, 14, 16, 2, 10, 4, 14, 9, 8, 14, 2, 1, 2, 1, 8, 7, 12, 10, 12, 10, 0, 13, 12, 4, 8, 8, 16, 8, 12, 12, 13, 4, 15, 1, 11, 12, 4, 6, 1, 9, 10, 6, 12, 5, 5, 8, 2, 9, 11, 1, 14, 4, 12, 8, 14, 4, 5, 10, 14, 1, 4, 8, 12, 6, 4, 9, 1, 13, 14, 3, 7, 12, 12, 10, 5, 2, 7, 1, 6, 6, 13, 3, 8, 1, 2, 13, 7, 6, 14, 7, 6, 8, 3, 3, 9, 13, 6, 13, 9, 7, 5, 14, 6, 4, 15, 6, 8, 8, 1, 11, 4, 2, 7, 6, 6, 8, 3, 14, 7, 2, 5, 5, 16, 8, 14, 15, 3, 8, 2, 12, 14, 4]);

const Expected: Int32Array = new Int32Array([0, 0, 0, 0, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), 1, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let difference: number = ((a - b) | 0);
    let sum: number = ((a + b) | 0);
    return (Math.sign((((Math.imul((Math.imul(16, difference) | 0), difference) | 0) - (Math.imul((Math.imul(x[2], sum) | 0), sum) | 0)) | 0)) | 0);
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
