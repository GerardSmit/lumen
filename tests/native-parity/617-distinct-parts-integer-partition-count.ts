const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 1, 1, 1, 2, 1, 3, 1, 4, 1, 5, 1, 6, 1, 7, 2, 1, 2, 2, 2, 3, 2, 4, 2, 5, 2, 6, 2, 7, 3, 1, 3, 2, 3, 3, 3, 4, 3, 5, 3, 6, 3, 7, 4, 1, 4, 2, 4, 3, 4, 4, 4, 5, 4, 6, 4, 7, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 5, 6, 5, 7, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 6, 7, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7, 8, 1, 8, 2, 8, 3, 8, 4, 8, 5, 8, 6, 8, 7, 9, 1, 9, 2, 9, 3, 9, 4, 9, 5, 9, 6, 9, 7, 10, 1, 10, 2, 10, 3, 10, 4, 10, 5, 10, 6, 10, 7, 11, 1, 11, 2, 11, 3, 11, 4, 11, 5, 11, 6, 11, 7, 12, 1, 12, 2, 12, 3, 12, 4, 12, 5, 12, 6, 12, 7, 13, 1, 13, 2, 13, 3, 13, 4, 13, 5, 13, 6, 13, 7, 14, 1, 14, 2, 14, 3, 14, 4, 14, 5, 14, 6, 14, 7, 15, 1, 15, 2, 15, 3, 15, 4, 15, 5, 15, 6, 15, 7, 16, 1, 16, 2, 16, 3, 16, 4, 16, 5, 16, 6, 16, 7, 17, 1, 17, 2, 17, 3, 17, 4, 17, 5, 17, 6, 17, 7, 18, 1, 18, 2, 18, 3, 18, 4, 18, 5, 18, 6, 18, 7, 19, 1, 19, 2, 19, 3, 19, 4, 19, 5, 19, 6, 19, 7]);

const Expected: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 0, 1, 2, 2, 2, 2, 2, 0, 0, 1, 2, 2, 2, 2, 0, 0, 1, 2, 3, 3, 3, 0, 0, 1, 2, 3, 4, 4, 0, 0, 0, 2, 3, 4, 5, 0, 0, 0, 1, 3, 4, 5, 0, 0, 0, 1, 3, 5, 6, 0, 0, 0, 1, 3, 5, 7, 0, 0, 0, 0, 2, 5, 7, 0, 0, 0, 0, 2, 5, 8, 0, 0, 0, 0, 1, 4, 8, 0, 0, 0, 0, 1, 4, 8, 0, 0, 0, 0, 1, 4, 8, 0, 0, 0, 0, 0, 3, 8, 0, 0, 0, 0, 0, 2, 7, 0, 0, 0, 0, 0, 2, 7, 0, 0, 0, 0, 0, 1, 6]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(20);
    for (let i: number = 0; (i <= x[0]); (i = ((i + 1) | 0))) {
        (ways[i] = 0);
    }
    (ways[0] = 1);
    for (let part: number = 1; (part <= x[1]); (part = ((part + 1) | 0))) {
        for (let n: number = x[0]; (n >= part); (n = ((n - 1) | 0))) {
            (ways[n] = ((ways[n] + ways[((n - part) | 0)]) | 0));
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
