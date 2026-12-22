const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([3, 0, 3, 1, 3, 4, 3, 5, 3, 6, 3, 7, 4, 0, 4, 1, 4, 2, 4, 3, 4, 6, 4, 7, 4, 9, 4, 10, 4, 11, 4, 13, 4, 14, 4, 15, 5, 0, 5, 1, 5, 5, 5, 6, 5, 9, 5, 12, 5, 14, 5, 15, 5, 16, 5, 18, 5, 26, 5, 30, 5, 31, 6, 0, 6, 1, 6, 2, 6, 5, 6, 7, 6, 11, 6, 28, 6, 30, 6, 33, 6, 47, 6, 55, 6, 57, 6, 58, 6, 62, 6, 63, 7, 0, 7, 1, 7, 22, 7, 43, 7, 58, 7, 64, 7, 71, 7, 76, 7, 79, 7, 124, 7, 125, 7, 126, 7, 127]);

const Expected: Int32Array = new Int32Array([0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, 0, 3, 3, 2, 2, 1, 2, 2, 1, 1, 1, 4, 0, 3, 2, 4, 2, 4, 1, 2, 3, 2, 3, 2, 5, 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 2, 0, 5, 3, 4, 4, 5, 6, 5, 3, 3, 2, 2, 7]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let best: number = 32;
    let full: number = (((((1 << n) | 0)) - 1) | 0);
    for (let s: number = 0; (s <= full); (s = ((s + 1) | 0))) {
        let left: number = ((((((((s << 1) | 0)) & full) | 0)) | (((s >> (((n - 1) | 0))) | 0))) | 0);
        let right: number = (((((s >> 1) | 0)) | ((((((s & 1) | 0)) << (((n - 1) | 0))) | 0))) | 0);
        if (((((((left ^ s) | 0) ^ right) | 0)) !== x[1])) {
            continue;
        }
        let count: number = 0;
        for (let m: number = s; (m !== 0); (m = ((m & ((m - 1) | 0)) | 0))) {
            (count = ((count + 1) | 0));
        }
        (best = (Math.min(best, count) | 0));
    }
    return ((best === 32) ? ((-1) | 0) : best);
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
