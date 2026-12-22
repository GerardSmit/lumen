const Width: number = 9;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 6, 8, 9, 1, 2, 3, 4, 13, 9, 9, 9, 9, 1, 1, 1, 1, 36, 3, 5, 8, 4, 5, 8, 6, 3, 5, 9, 9, 4, 2, 9, 6, 1, 9, 20, 6, 5, 1, 2, 9, 9, 7, 5, 0, 1, 1, 2, 2, 1, 7, 8, 7, 11, 6, 5, 9, 5, 1, 7, 1, 8, 21, 1, 2, 2, 8, 2, 9, 2, 8, 19, 4, 2, 9, 5, 3, 2, 6, 7, 0, 6, 6, 8, 1, 8, 4, 3, 8, 8, 3, 4, 5, 9, 2, 1, 1, 5, 9, 7, 9, 8, 3, 6, 9, 6, 1, 27, 3, 7, 8, 9, 3, 5, 2, 6, 24, 6, 9, 7, 2, 7, 6, 7, 8, 8, 5, 8, 4, 6, 8, 9, 8, 4, 8, 1, 7, 4, 4, 3, 7, 3, 3, 13, 2, 6, 5, 4, 3, 1, 9, 2, 7, 5, 3, 9, 7, 5, 1, 5, 2, 5, 9, 2, 7, 6, 8, 3, 9, 5, 22, 1, 1, 4, 1, 8, 3, 6, 4, 8, 3, 4, 2, 3, 1, 8, 9, 3, 19, 3, 9, 8, 8, 8, 2, 3, 2, 3, 6, 2, 8, 6, 2, 3, 5, 9, 5, 4, 8, 3, 5, 6, 8, 4, 9, 13, 7, 4, 7, 8, 6, 2, 9, 4, 26, 4, 8, 5, 8, 8, 4, 3, 1, 12, 2, 8, 1, 7, 5, 3, 4, 7, 3, 4, 9, 1, 6, 3, 4, 5, 6, 19, 3, 7, 8, 2, 4, 3, 9, 6, 14, 4, 2, 2, 6, 3, 8, 5, 4, 22, 7, 2, 9, 4, 2, 9, 3, 5, 8, 8, 6, 6, 4, 3, 3, 5, 2, 13, 6, 6, 8, 7, 3, 9, 1, 8, 12, 1, 8, 8, 5, 2, 3, 1, 3, 2, 2, 7, 3, 5, 6, 1, 4, 4, 23, 8, 7, 2, 4, 8, 9, 2, 4, 21, 3, 1, 5, 1, 3, 8, 5, 3, 5, 1, 2, 6, 3, 7, 5, 8, 4, 1, 5, 9, 7, 3, 4, 2, 4, 1, 25, 7, 9, 2, 2, 5, 9, 6, 7, 6, 4, 4, 4, 4, 5, 2, 4, 7, 9, 5, 6, 2, 1, 6, 1, 7, 4, 13, 7, 9, 4, 9, 4, 3, 8, 3, 9, 5, 8, 8, 4, 9, 6, 5, 6, 26, 1, 8, 7, 5, 2, 8, 4, 3, 18, 6, 1, 3, 9, 7, 4, 7, 1, 9, 9, 9, 4, 6, 6, 2, 2, 1, 5, 4, 1, 2, 2, 9, 8, 4, 2, 17, 2, 3, 1, 2, 2, 6, 5, 6, 21, 5, 3, 1, 9, 2, 3, 1, 3, 23, 9, 5, 9, 6, 4, 8, 1, 6, 16, 2, 8, 6, 1, 2, 8, 2, 3, 14, 1, 6, 2, 5, 8, 2, 4, 1, 5, 2, 8, 6, 1, 5, 9, 6, 2, 24, 2, 7, 9, 3, 4, 8, 8, 8, 6, 9, 5, 9, 6, 3, 6, 8, 1, 11, 7, 1, 9, 2, 9, 2, 4, 2, 15, 4, 9, 9, 7, 9, 5, 6, 1, 3]);

const Expected: Int32Array = new Int32Array([0, 14, 12, 11, 47, 0, 1000, 35, 1000, 0, 9, 5, 65, 39, 18, 24, 29, 5, 5, 66, 1000, 1000, 4, 6, 40, 61, 9, 6, 36, 35, 1000, 9, 16, 9, 2, 1000, 63, 13, 4, 1000, 15, 17, 32, 9, 1000, 42, 3, 3, 1000, 1000, 1000, 15, 30, 3, 1000, 24, 11, 34, 2]);

function Solve(x: Int32Array): number {
    let cost: Int32Array = new Int32Array(37);
    let next: Int32Array = new Int32Array(37);
    let target: number = x[8];
    for (let o: number = 1; (o <= target); (o = ((o + 1) | 0))) {
        (cost[o] = 1000);
    }
    (cost[0] = 0);
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        for (let o: number = 0; (o <= target); (o = ((o + 1) | 0))) {
            (next[o] = cost[o]);
        }
        for (let o: number = 0; (o <= target); (o = ((o + 1) | 0))) {
            for (let u: number = 1; (u <= 3); (u = ((u + 1) | 0))) {
                let output: number = (Math.min(target, ((o + (Math.min(x[i], (Math.imul(u, u) | 0)) | 0)) | 0)) | 0);
                (next[output] = (Math.min(next[output], ((cost[o] + (Math.imul(x[((4 + i) | 0)], u) | 0)) | 0)) | 0));
            }
        }
        for (let o: number = 0; (o <= target); (o = ((o + 1) | 0))) {
            (cost[o] = next[o]);
        }
    }
    return cost[target];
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
