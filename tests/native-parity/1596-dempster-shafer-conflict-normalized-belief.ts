const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([8, 0, 0, 8, 0, 0, 8, 0, 4, 2, 3, 3, 0, 8, 0, 8, 4, 2, 4, 1, 0, 3, 2, 5, 2, 6, 4, 1, 5, 1, 4, 4, 0, 4, 2, 0, 1, 4, 2, 1, 0, 7, 0, 0, 0, 2, 0, 0, 2, 3, 5, 1, 1, 0, 5, 1, 1, 0, 0, 0, 4, 3, 5, 1, 0, 0, 0, 4, 0, 0, 0, 6, 3, 2, 0, 1, 3, 0, 2, 3, 1, 4, 1, 6, 3, 1, 0, 0, 0, 1, 6, 1, 1, 0, 3, 2, 2, 4, 1, 0, 4, 2, 0, 2, 3, 2, 3, 0, 1, 2, 1, 4, 2, 0, 1, 2, 1, 2, 5, 2, 3, 1, 1, 4, 3, 3, 0, 0, 1, 4, 4, 3, 5, 0, 2, 0, 7, 1, 1, 3, 3, 1, 0, 4, 1, 0, 4, 2, 1, 0, 1, 2, 0, 1, 1, 1, 2, 2, 0, 0, 1, 2, 2, 2, 0, 0, 1, 2, 0, 1, 0, 0, 1, 6, 0, 7, 1, 1, 7, 0, 4, 1, 1, 1, 0, 0, 1, 7, 1, 0, 0, 0, 0, 0, 1, 1, 7, 0, 0, 0, 0, 2, 3, 3, 0, 0, 0, 0, 0, 6, 1, 6, 2, 1, 1, 0, 0, 6, 0, 1, 0, 2, 0, 2, 4, 2, 0, 8, 2, 1, 0, 0, 5, 1, 2, 1, 2, 3, 0, 7, 3, 3, 0, 6, 0, 3, 3, 0, 1, 0, 0, 1, 1, 4, 0, 0, 0, 3, 0, 0]);

const Expected: Int32Array = new Int32Array([((-1) | 0), 100, 56, 0, 69, 17, 36, 70, 14, 23, 0, 0, 61, 66, 12, 73, 0, 0, 34, 45, 9, 37, 72, 43, 30, 42, 56, 15, 30, 59, 31, 37, 37, 71, 83, 23, 54, 20, 11, 25, 27, 12, 0, 1, 87, 52, 12, 12, 12, 87, 31, 0, 3, 33, 0, 0, 0, 25, 68, 4, 13, 27, 11, 12, 0]);

function Solve(x: Int32Array): number {
    let l0: number = x[0];
    let l1: number = x[1];
    let r0: number = x[2];
    let r1: number = x[3];
    let neitherL: number = ((((8 - l0) | 0) - l1) | 0);
    let neitherR: number = ((((8 - r0) | 0) - r1) | 0);
    let valid: number = ((((64 - (Math.imul(l0, r1) | 0)) | 0) - (Math.imul(l1, r0) | 0)) | 0);
    if ((valid === 0)) {
        return ((-1) | 0);
    }
    return (((Math.imul(100, ((((((Math.imul(l0, r0) | 0) + (Math.imul(l0, neitherR) | 0)) | 0) + (Math.imul(neitherL, r0) | 0)) | 0))) | 0) / valid) | 0);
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
