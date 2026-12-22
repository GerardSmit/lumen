const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 5, 0, 1, 5, 5, 5, 2, 9, 9, 9, 1, 10, 10, 9, 1, 19, 19, 9, 1, 6, 29, 4, 2, 5, 12, 4, 2, 13, 13, 1, 2, 53, 53, 8, 2, 3, 3, 3, 2, 21, 42, 2, 3, 37, 51, 1, 1, 37, 49, 9, 2, 20, 42, 7, 3, 16, 60, 1, 1, 16, 29, 10, 3, 14, 60, 9, 3, 10, 17, 7, 1, 0, 55, 3, 2, 2, 40, 6, 1, 0, 2, 0, 1, 1, 14, 1, 3, 6, 26, 1, 3, 13, 18, 0, 2, 5, 29, 4, 1, 0, 5, 8, 1, 24, 41, 4, 1, 1, 17, 4, 2, 32, 59, 2, 2, 5, 7, 7, 2, 9, 33, 1, 2, 3, 4, 7, 3, 2, 2, 0, 3, 1, 7, 7, 1, 1, 2, 3, 1, 12, 21, 3, 3, 1, 46, 6, 2, 8, 37, 0, 2, 2, 35, 9, 2, 1, 22, 2, 2, 8, 52, 4, 1, 18, 42, 6, 1, 3, 3, 8, 2, 29, 50, 8, 2, 0, 15, 1, 1, 14, 39, 9, 2, 22, 37, 0, 1, 42, 50, 8, 1, 11, 57, 7, 2, 8, 20, 6, 3, 23, 25, 7, 1, 7, 19, 9, 1, 21, 50, 6, 1, 5, 30, 8, 3, 35, 53, 7, 1, 5, 56, 8, 3, 14, 19, 3, 2, 3, 3, 3, 2, 12, 42, 5, 2, 43, 43, 6, 2, 0, 38, 1, 3, 27, 33, 10, 3, 6, 6, 3, 3, 17, 34, 9, 1, 7, 9, 2, 2, 48, 56, 0, 2]);

const Expected: Int32Array = new Int32Array([0, 1, 0, 1, 1, 0, 0, 1, 1, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1]);

function Solve(x: Int32Array): number {
    let n: number = x[1];
    let p: number = x[2];
    let z: number = x[3];
    let delta: number = (((Math.imul(10, x[0]) | 0) - (Math.imul(n, p) | 0)) | 0);
    return (((delta > 0) && ((Math.imul(delta, delta) | 0) > (Math.imul((Math.imul((Math.imul((Math.imul(n, z) | 0), z) | 0), p) | 0), (((10 - p) | 0))) | 0))) ? 1 : 0);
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
