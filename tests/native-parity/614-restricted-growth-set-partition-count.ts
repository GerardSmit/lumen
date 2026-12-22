const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 2, 1, 2, 2, 3, 1, 3, 2, 3, 3, 4, 1, 4, 2, 4, 3, 4, 4, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7]);

const Expected: Int32Array = new Int32Array([1, 1, 1, 1, 3, 1, 1, 7, 6, 1, 1, 15, 25, 10, 1, 1, 31, 90, 65, 15, 1, 1, 63, 301, 350, 140, 21, 1]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(8);
    (ways[0] = 1);
    for (let k: number = 1; (k <= x[1]); (k = ((k + 1) | 0))) {
        (ways[k] = 0);
    }
    for (let i: number = 0; (i < x[0]); (i = ((i + 1) | 0))) {
        for (let k: number = x[1]; (k > 0); (k = ((k - 1) | 0))) {
            (ways[k] = (((Math.imul(k, ways[k]) | 0) + ways[((k - 1) | 0)]) | 0));
        }
        (ways[0] = 0);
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
