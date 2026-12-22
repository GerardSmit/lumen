const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 0, 1, 1, 2, 0, 2, 1, 2, 2, 3, 0, 3, 1, 3, 2, 3, 3, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7]);

const Expected: Int32Array = new Int32Array([1, 0, 1, 1, 0, 1, 4, 1, 0, 1, 11, 11, 1, 0, 1, 26, 66, 26, 1, 0, 1, 57, 302, 302, 57, 1, 0, 1, 120, 1191, 2416, 1191, 120, 1, 0]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(8);
    for (let i: number = 1; (i < 8); (i = ((i + 1) | 0))) {
        (ways[i] = 0);
    }
    (ways[0] = 1);
    for (let n: number = 2; (n <= x[0]); (n = ((n + 1) | 0))) {
        for (let k: number = ((n - 1) | 0); (k >= 0); (k = ((k - 1) | 0))) {
            (ways[k] = (((Math.imul((((k + 1) | 0)), ways[k]) | 0) + (((k > 0) ? (Math.imul((((n - k) | 0)), ways[((k - 1) | 0)]) | 0) : 0))) | 0));
        }
    }
    return ways[x[1]];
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
