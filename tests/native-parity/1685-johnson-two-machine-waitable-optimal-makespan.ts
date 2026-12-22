const Width: number = 8;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 8, 1, 7, 2, 1, 8, 2, 7, 1, 1, 1, 1, 2, 2, 2, 2, 5, 0, 7, 5, 4, 2, 8, 8, 5, 3, 8, 5, 0, 9, 8, 9, 7, 2, 9, 2, 3, 2, 8, 8, 8, 6, 2, 8, 2, 4, 9, 2, 0, 2, 5, 3, 7, 7, 9, 8, 8, 1, 7, 8, 4, 1, 1, 0, 9, 3, 8, 3, 6, 1, 5, 4, 7, 5, 1, 7, 4, 4, 5, 3, 6, 2, 3, 7, 9, 4, 0, 4, 2, 0, 7, 8, 6, 1, 6, 0, 2, 1, 3, 0, 7, 1, 9, 0, 1, 0, 7, 9, 6, 5, 7, 6, 8, 7, 1, 1, 8, 4, 5, 9, 7, 0, 7, 7, 6, 0, 9, 7, 5, 7, 5, 4, 7, 4, 5, 1, 3, 9, 6, 4, 1, 0, 5, 5, 0, 5, 2, 9, 4, 8, 3, 9, 3, 3, 8, 6, 0, 1, 2, 5, 0, 6, 6, 5, 0, 9, 0, 2, 1, 5, 0, 6, 8, 8, 9, 3, 5, 6, 0, 2, 0, 2, 2, 5, 8, 2, 0, 6, 3, 8, 0, 8, 1, 4, 5, 8, 8, 7, 3, 4, 0, 9, 8, 9, 7, 7, 6, 3, 0, 4, 4, 1, 2, 3, 8, 9, 2, 1, 4, 0, 1, 2, 1, 8, 8, 0, 4, 8, 7, 2, 3, 2, 6, 3, 8, 4, 9, 5, 0, 6, 2, 2, 7, 2, 5, 3, 3, 5, 8, 9, 4, 1, 1, 9, 5, 2, 7, 1, 1, 2, 8, 1, 3, 7, 3, 2, 2, 1, 0, 0, 9, 8, 9, 4, 8, 8, 6, 1, 5, 3, 1, 1, 8, 0, 8, 4, 3, 6, 7, 9, 5, 2, 5, 4, 7, 4, 2, 9, 5, 8, 2, 1, 7, 3, 5, 2, 4, 0, 9, 8, 5, 3, 9, 9, 7, 7, 4, 1, 0, 5, 5, 8, 4, 7, 3, 9, 2, 7, 0, 9, 7, 4, 1, 7, 4, 5, 2, 6, 9, 7, 4, 9, 9, 7, 9, 1, 4, 0, 0, 5, 4, 4, 9, 9, 8, 3, 0, 3, 7, 4, 2, 4, 1, 0, 0, 8, 7, 9, 9, 2, 0, 2, 5, 6, 9, 7, 7, 9, 2, 5, 1, 6, 5, 7, 4, 2, 3, 2, 6, 3, 1, 7, 7, 7, 6, 8, 1, 6, 4, 2, 8, 5, 8, 4, 3, 6, 0, 4, 0, 9, 6, 8, 7, 3, 1, 5, 2, 1, 4, 6, 5, 7, 4, 3, 1, 7, 3, 7, 4, 9, 3, 5, 1, 0, 1, 5, 2, 1, 1, 2, 5, 4, 1, 1, 7, 5, 3, 6, 0, 3, 0, 1, 0, 6, 0, 0, 7, 4, 8, 9, 4, 6, 3, 9, 2, 8, 5, 9, 5, 5, 1, 7, 9, 6, 5, 6, 5, 4, 1, 4, 3, 8, 1, 6, 5, 6, 9, 9, 3, 2, 9, 7, 7, 7, 2, 4, 2, 7, 0, 1, 1, 3, 6, 9, 6, 5, 0, 2, 8, 6, 6, 0, 6, 4, 6, 9, 3, 5, 9, 3]);

const Expected: Int32Array = new Int32Array([0, 19, 9, 25, 29, 24, 26, 31, 24, 26, 23, 21, 17, 19, 24, 27, 29, 22, 22, 25, 20, 17, 28, 13, 21, 23, 29, 22, 12, 22, 23, 18, 24, 20, 18, 30, 21, 27, 25, 25, 32, 29, 24, 33, 14, 29, 24, 27, 24, 19, 29, 25, 24, 20, 25, 9, 22, 9, 31, 25, 27, 30, 23, 19, 20, 28]);

function Solve(x: Int32Array): number {
    let order: Int32Array = new Int32Array(4);
    let left: number = 0;
    let right: number = 3;
    let seen: number = 0;
    for (let n: number = 0; (n < 4); (n = ((n + 1) | 0))) {
        let best: number = 1024;
        let slot: number = 0;
        let front: number = 0;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            if (((((seen & (((1 << i) | 0))) | 0)) !== 0)) {
                continue;
            }
            if ((x[i] < best)) {
                (best = x[i]);
                (slot = i);
                (front = 1);
            }
            if ((x[((4 + i) | 0)] < best)) {
                (best = x[((4 + i) | 0)]);
                (slot = i);
                (front = 0);
            }
        }
        (seen = ((seen | ((1 << slot) | 0)) | 0));
        if ((front !== 0)) {
            (order[(left++)] = slot);
        }
        else {
            (order[(right--)] = slot);
        }
    }
    let first: number = 0;
    let second: number = 0;
    for (let n: number = 0; (n < 4); (n = ((n + 1) | 0))) {
        let i: number = order[n];
        (first = ((first + x[i]) | 0));
        (second = (((Math.max(first, second) | 0) + x[((i + 4) | 0)]) | 0));
    }
    return second;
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
