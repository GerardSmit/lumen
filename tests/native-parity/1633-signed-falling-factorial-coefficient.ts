const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0, 9, 0, 10, 1, 0, 1, 1, 1, 2, 1, 3, 1, 4, 1, 5, 1, 6, 1, 7, 1, 8, 1, 9, 1, 10, 2, 0, 2, 1, 2, 2, 2, 3, 2, 4, 2, 5, 2, 6, 2, 7, 2, 8, 2, 9, 2, 10, 3, 0, 3, 1, 3, 2, 3, 3, 3, 4, 3, 5, 3, 6, 3, 7, 3, 8, 3, 9, 3, 10, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 4, 5, 4, 6, 4, 7, 4, 8, 4, 9, 4, 10, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 5, 6, 5, 7, 5, 8, 5, 9, 5, 10, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 6, 7, 6, 8, 6, 9, 6, 10, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7, 7, 8, 7, 9, 7, 10, 8, 0, 8, 1, 8, 2, 8, 3, 8, 4, 8, 5, 8, 6, 8, 7, 8, 8, 8, 9, 8, 10, 9, 0, 9, 1, 9, 2, 9, 3, 9, 4, 9, 5, 9, 6, 9, 7, 9, 8, 9, 9, 9, 10]);

const Expected: Int32Array = new Int32Array([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, ((-1) | 0), 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, ((-3) | 0), 1, 0, 0, 0, 0, 0, 0, 0, 0, ((-6) | 0), 11, ((-6) | 0), 1, 0, 0, 0, 0, 0, 0, 0, 24, ((-50) | 0), 35, ((-10) | 0), 1, 0, 0, 0, 0, 0, 0, ((-120) | 0), 274, ((-225) | 0), 85, ((-15) | 0), 1, 0, 0, 0, 0, 0, 720, ((-1764) | 0), 1624, ((-735) | 0), 175, ((-21) | 0), 1, 0, 0, 0, 0, ((-5040) | 0), 13068, ((-13132) | 0), 6769, ((-1960) | 0), 322, ((-28) | 0), 1, 0, 0, 0, 40320, ((-109584) | 0), 118124, ((-67284) | 0), 22449, ((-4536) | 0), 546, ((-36) | 0), 1, 0]);

function Solve(x: Int32Array): number {
    let work: Int32Array = new Int32Array(11);
    for (let i: number = 0; (i < 11); (i = ((i + 1) | 0))) {
        (work[i] = 0);
    }
    (work[0] = 1);
    for (let n: number = 1; (n <= x[0]); (n = ((n + 1) | 0))) {
        for (let k: number = n; (k > 0); (k = ((k - 1) | 0))) {
            (work[k] = ((work[((k - 1) | 0)] - (Math.imul((((n - 1) | 0)), work[k]) | 0)) | 0));
        }
        (work[0] = (Math.imul(work[0], ((1 - n) | 0)) | 0));
    }
    return work[x[1]];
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
