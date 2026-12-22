const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 3, 5, 2, 3, 5, 1, 2, 3, 2, 9, 5, 1, 4, 4, 1, 9, 5, 1, 1, 4, 4, 19, 5, 17, 17, 2, 11, 18, 1, 27, 34, 6, 3, 6, 1, 9, 13, 1, 11, 29, 2, 9, 15, 3, 21, 21, 4, 1, 2, 1, 9, 16, 5, 1, 28, 1, 14, 25, 5, 1, 11, 1, 33, 38, 3, 18, 32, 1, 2, 17, 4, 16, 25, 2, 27, 41, 2, 0, 2, 5, 3, 34, 5, 0, 39, 3, 9, 13, 5, 0, 6, 1, 26, 41, 5, 18, 32, 2, 0, 37, 5, 1, 10, 3, 1, 31, 6, 0, 7, 4, 8, 20, 5, 0, 8, 1, 11, 16, 4, 2, 6, 1, 0, 2, 4, 15, 22, 5, 3, 26, 2, 15, 16, 6, 17, 22, 4, 4, 4, 5, 24, 29, 4, 1, 1, 4, 20, 22, 6, 18, 25, 2, 5, 11, 2, 22, 28, 6, 8, 8, 5, 9, 29, 6, 16, 23, 3, 7, 24, 1, 4, 5, 4, 0, 10, 3, 5, 13, 3, 7, 8, 1, 1, 6, 6, 23, 23, 4, 2, 12, 1, 18, 31, 2, 5, 14, 2, 5, 26, 1, 3, 24, 6, 8, 11, 5, 12, 35, 1]);

const Expected: Int32Array = new Int32Array([0, 0, 1, 0, 0, 0, 0, 2, 0, 1, 2, 1, 0, 1, 1, 0, 1, 1, 0, 1, 0, 2, 1, 2, 1, 1, 0, 4, 0, 0, 0, 1, 1, 0, 0, 5, 0, 1, 0, 4, 0, 0, 4, 2, 3, 0, 0, 2, 0, 4, 0, 1, 2, 0, 4, 0, 0, 2, 0, 1, 0, 2, 0, 0, 1, 1, 0, 2, 3, 1]);

function Solve(x: Int32Array): number {
    let v: number = x[0];
    let q: number = x[1];
    for (let level: number = 1; (level <= x[2]); (level = ((level + 1) | 0))) {
        (v = (Math.imul(v, 3) | 0));
        if (((q < v) && (v < (Math.imul(2, q) | 0)))) {
            return level;
        }
        if ((v >= (Math.imul(2, q) | 0))) {
            (v = ((v - (Math.imul(2, q) | 0)) | 0));
        }
    }
    return 0;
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
