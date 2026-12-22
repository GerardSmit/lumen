const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 2, 1, 2, 3, 3, 1, 3, 3, 3, 5, 4, 1, 4, 3, 4, 5, 4, 7, 5, 1, 5, 3, 5, 5, 5, 7, 5, 9, 6, 1, 6, 3, 6, 5, 6, 7, 6, 9, 6, 11, 7, 1, 7, 3, 7, 5, 7, 7, 7, 9, 7, 11, 7, 13]);

const Expected: Int32Array = new Int32Array([1, 1, 2, 1, 3, 5, 1, 5, 9, 14, 1, 8, 18, 28, 42, 1, 13, 37, 62, 90, 132, 1, 21, 73, 143, 213, 297, 429]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(8);
    (ways[0] = 1);
    for (let n: number = 1; (n <= x[0]); (n = ((n + 1) | 0))) {
        (ways[n] = 0);
        for (let split: number = 0; ((split < n) && ((((Math.imul(2, split) | 0) + 1) | 0) <= x[1])); (split = ((split + 1) | 0))) {
            (ways[n] = ((ways[n] + (Math.imul(ways[split], ways[((((n - 1) | 0) - split) | 0)]) | 0)) | 0));
        }
    }
    return ways[x[0]];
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
