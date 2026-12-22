const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 1, 2, 3, 4, 5, 2, 2, 2, 3, 3, 5, 5, 7, 4, 5, 13, 9, 9, 6, 11, 3, 10, 11, 5, 15, 1, 0, 5, 8, 5, 12, 5, 11, 0, 12, 3, 13, 9, 9, 11, 0, 7, 3, 10, 8, 9, 8, 0, 5, 12, 3, 10, 14, 5, 15, 1, 13, 12, 3, 10, 14, 11, 6, 8, 8, 4, 6, 1, 1, 7, 10, 7, 15, 11, 1, 9, 2, 0, 12, 14, 12, 3, 8, 14, 1, 15, 14, 1, 5, 4, 1, 5, 9, 11, 14, 2, 10, 5, 1, 11, 5, 8, 1, 11, 12, 14, 4, 3, 0, 4, 8, 10, 3, 1, 1, 15, 5, 15, 12, 10, 15, 7, 1, 11, 8, 15, 10, 11, 15, 11, 4, 10, 6, 10, 3, 2, 2, 5, 4, 9, 14, 8, 0, 8, 8, 5, 15, 0, 6, 11, 1, 10, 9, 1, 7, 8, 2, 3, 9, 15, 1, 5, 2, 13, 12, 11, 8, 7, 7, 10, 9, 15, 1, 14, 13, 4, 8, 1, 6, 12, 4, 13, 14, 5, 13, 14, 7, 5, 9, 6, 11, 15, 6, 3, 9, 10, 14]);

const Expected: Int32Array = new Int32Array([((-2) | 0), ((-2) | 0), 0, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), 1, ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-1) | 0), 1, 1, ((-2) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), 1, ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), 1, ((-1) | 0), ((-2) | 0), ((-2) | 0), 1, ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), ((-2) | 0), 1, ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let u: number = x[0];
    let v: number = x[1];
    let w: number = x[2];
    let sum: number = ((((u + v) | 0) + w) | 0);
    let longSide: number = (Math.max(u, (Math.max(v, w) | 0)) | 0);
    if ((sum <= (Math.imul(2, longSide) | 0))) {
        return ((-2) | 0);
    }
    return (Math.sign((((((((Math.imul(u, u) | 0) + (Math.imul(v, v) | 0)) | 0) + (Math.imul(w, w) | 0)) | 0) - (Math.imul((Math.imul(2, longSide) | 0), longSide) | 0)) | 0)) | 0);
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
