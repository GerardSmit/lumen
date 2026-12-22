const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3, 2, 3, 5, 4, 9, 7, 18, 2, 2, 2, 2, 2, 2, 8, 4, 9, 5, 5, 8, 5, 13, 6, 9, 3, 5, 9, 8, 3, 6, 6, 2, 6, 9, 4, 21, 1, 8, 3, 8, 9, 9, 8, 5, 4, 7, 7, 6, 9, 22, 2, 2, 4, 2, 7, 7, 4, 9, 3, 7, 4, 6, 4, 20, 8, 3, 3, 7, 6, 6, 15, 6, 5, 7, 2, 8, 1, 3, 9, 7, 8, 4, 4, 3, 3, 6, 3, 3, 2, 1, 2, 4, 8, 8, 2, 2, 7, 6, 20, 1, 1, 7, 1, 3, 4, 21, 8, 3, 5, 7, 1, 6, 7, 5, 7, 4, 2, 1, 2, 4, 8, 9, 1, 4, 2, 3, 23, 2, 4, 5, 3, 9, 1, 8, 1, 8, 3, 7, 8, 5, 16, 9, 2, 1, 9, 9, 4, 8, 1, 8, 1, 9, 1, 6, 5, 6, 3, 8, 8, 8, 9, 4, 1, 8, 2, 2, 2, 8, 12, 5, 3, 5, 4, 1, 4, 5, 8, 7, 2, 1, 8, 3, 20, 2, 2, 2, 1, 8, 8, 8, 8, 4, 4, 3, 8, 5, 19, 7, 9, 9, 1, 2, 9, 6, 6, 9, 1, 2, 9, 2, 23, 3, 4, 4, 8, 5, 3, 20, 3, 3, 8, 2, 2, 4, 17, 7, 9, 1, 4, 9, 1, 18, 6, 4, 2, 2, 3, 6, 21, 2, 5, 5, 9, 7, 5, 9, 4, 3, 5, 4, 1, 5, 18, 1, 2, 2, 7, 3, 1, 14, 4, 3, 7, 9, 1, 7, 14, 2, 4, 4, 2, 7, 1, 23, 9, 3, 2, 5, 4, 6, 2, 3, 6, 1, 3, 2, 3, 24, 9, 9, 5, 7, 6, 4, 21, 8, 1, 3, 1, 4, 6, 7, 5, 1, 3, 2, 1, 7, 12, 2, 6, 9, 9, 6, 6, 15, 8, 6, 9, 5, 4, 7, 15, 6, 8, 3, 6, 2, 5, 7, 8, 5, 3, 5, 9, 5, 18, 5, 9, 1, 9, 7, 4, 9, 3, 7, 5, 4, 3, 7, 15, 6, 2, 4, 1, 8, 8, 18, 3, 4, 4, 5, 6, 4, 6, 6, 7, 6, 8, 1, 2, 19, 3, 1, 9, 3, 3, 1, 1, 9, 1, 7, 8, 4, 4, 16]);

const Expected: Int32Array = new Int32Array([1, 0, 18, 8, 0, 3, 0, 8, 0, 4, 0, 0, 6, 3, 4, 0, 21, 7, 4, 0, 8, 64, 8, 0, 8, 0, 5, 0, 8, 0, 18, 0, 20, 0, 36, 0, 9, 0, 14, 28, 0, 2, 0, 42, 0, 0, 0, 30, 0, 72, 9, 15, 0, 6, 0, 1, 16]);

function Solve(x: Int32Array): number {
    let mod: number = x[6];
    let best: number = 2147483647;
    let values: Int32Array = new Int32Array(64);
    (values[0] = 1);
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        for (let m: number = 0; (m < (((1 << i) | 0))); (m = ((m + 1) | 0))) {
            let value: number = (Math.imul(values[m], x[i]) | 0);
            (values[((m | (((1 << i) | 0))) | 0)] = value);
            if ((((value % mod) | 0) === 0)) {
                (best = (Math.min(best, value) | 0));
            }
        }
    }
    return ((best === 2147483647) ? 0 : best);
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
