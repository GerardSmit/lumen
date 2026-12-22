const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 6, 2, 3, 2, 6, ((-3) | 0), 2, 6, ((-4) | 0), 2, 6, 0, 3, 11, 2, 5, 17, 12, 14, 5, 17, 9, 2, 1, 11, 8, 17, 9, 10, 15, 6, 14, 7, 1, 1, 17, 15, 6, 14, 13, 1, 11, 14, 16, 3, 11, 7, 1, 12, 14, 17, 16, 3, 16, 8, 5, 2, 6, 2, 15, 10, 1, 9, 3, 6, 10, 16, 16, 1, 9, 8, 10, 6, 11, 4, 1, 5, 17, 15, 8, 16, 13, 6, 9, 7, 16, 3, 7, 13, 15, 10, 6, 4, 4, 9, 7, 13, 3, 6, 9, 2, 7, 7, 1, 6, 8, 1, 6, 10, 2, 5, 13, 5, 11, 1, 5, 13, 4, 4, 3, 16, 9, 5, 17, 16, 6, 10, 14, 3, 4, 8, 6, 10, 13, 17, 2, 5, 15, 6, 16, 11, 1, 5, 3, 8, 15, 6, 4, 11, 10, 1, 1, 16, 11, 16, 16, 14, 4, 15, 4, 7, 9, 7, 1, 1, 4, 15, 12, 2, 6, 5, 10, 12, 5, 17, 5, 7, 16, 15, 1, 15, 5, 2, 8, 2, 17]);

const Expected: Int32Array = new Int32Array([((-2) | 0), 0, 0, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, 1, ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), 1, ((-1) | 0), ((-1) | 0), 1, 1, ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), 1, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, 1, 1, ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let denom: number = ((x[0] - x[1]) | 0);
    if ((denom === 0)) {
        return ((-2) | 0);
    }
    return (Math.imul((Math.sign((((Math.imul(x[0], x[1]) | 0) - (Math.imul(x[2], denom) | 0)) | 0)) | 0), (Math.sign(denom) | 0)) | 0);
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
