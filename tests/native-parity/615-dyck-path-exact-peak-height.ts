const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 2, 1, 2, 2, 3, 1, 3, 2, 3, 3, 4, 1, 4, 2, 4, 3, 4, 4, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7, 8, 1, 8, 2, 8, 3, 8, 4, 8, 5, 8, 6, 8, 7, 8, 8, 9, 1, 9, 2, 9, 3, 9, 4, 9, 5, 9, 6, 9, 7, 9, 8, 9, 9]);

const Expected: Int32Array = new Int32Array([1, 1, 1, 1, 3, 1, 1, 7, 5, 1, 1, 15, 18, 7, 1, 1, 31, 57, 33, 9, 1, 1, 63, 169, 132, 52, 11, 1, 1, 127, 482, 484, 247, 75, 13, 1, 1, 255, 1341, 1684, 1053, 410, 102, 15, 1]);

function Solve(x: Int32Array): number {
    let low: Int32Array = new Int32Array(10);
    let high: Int32Array = new Int32Array(10);
    for (let i: number = 0; (i < 10); (i = ((i + 1) | 0))) {
        (low[i] = 0);
        (high[i] = 0);
    }
    (low[0] = 1);
    (high[0] = 1);
    let maximum: number = x[1];
    for (let t: number = 0; (t < (Math.imul(2, x[0]) | 0)); (t = ((t + 1) | 0))) {
        for (let i: number = ((t % 2) | 0); (i <= maximum); (i = ((i + 2) | 0))) {
            if ((i > 0)) {
                (low[((i - 1) | 0)] = ((low[((i - 1) | 0)] + low[i]) | 0));
                (high[((i - 1) | 0)] = ((high[((i - 1) | 0)] + high[i]) | 0));
            }
            if ((i < maximum)) {
                (high[((i + 1) | 0)] = ((high[((i + 1) | 0)] + high[i]) | 0));
            }
            if ((i < ((maximum - 1) | 0))) {
                (low[((i + 1) | 0)] = ((low[((i + 1) | 0)] + low[i]) | 0));
            }
            (low[i] = 0);
            (high[i] = 0);
        }
    }
    return ((high[0] - low[0]) | 0);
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
