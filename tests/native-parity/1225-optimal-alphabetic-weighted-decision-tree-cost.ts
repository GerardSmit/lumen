const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 2, 22, 1, 1, 1, 22, 10, 13, 6, 17, 2, 5, 13, 15, 15, 6, 8, 8, 4, 10, 16, 11, 14, 2, 10, 7, 5, 11, 7, 16, 9, 17, 14, 12, 11, 6, 11, 1, 6, 16, 3, 5, 7, 0, 8, 4, 11, 12, 16, 11, 15, 0, 1, 3, 5, 8, 3, 0, 1, 11, 6, 10, 7, 7, 2, 9, 4, 6, 13, 7, 3, 8, 7, 6, 2, 9, 5, 5, 1, 17, 17, 5, 3, 13, 9, 9, 2, 3, 6, 1, 0, 13, 15, 14, 10, 13, 8, 12, 13, 11, 5, 10, 11, 2, 9, 4, 15, 12, 0, 9, 5, 9, 17, 2, 14, 2, 5, 8, 9, 16, 9, 16, 16, 11, 17, 9, 0, 16, 12, 15, 11, 4, 6, 6, 8, 16, 11, 15, 0, 5, 7, 6, 2, 12, 1, 4, 1, 6, 10, 0, 17, 0, 5, 7, 9, 0, 3, 12, 14, 1, 5, 9, 15, 9, 8, 17, 11, 14, 8, 9, 0, 17, 13, 5, 1, 11, 5, 10, 2, 11, 8, 8, 8, 8, 2, 6, 8, 13, 15, 3, 11, 13, 17, 13, 16, 7, 2, 5, 3, 1, 15, 6, 17, 7, 3, 2, 14, 3, 12, 16, 12, 2, 8, 9, 7, 7, 6, 5, 15, 17, 6, 16, 8, 11, 9, 17, 16, 6, 5, 16, 6, 3, 0, 10, 14, 8, 10, 6, 11, 12, 8, 17, 0, 4, 2, 3, 12, 2, 4, 11, 10, 3, 14, 14, 5, 13, 15, 8, 12, 1, 17, 3, 13, 13, 0, 11, 3, 5, 6, 8, 11, 13, 12, 16, 0, 16, 8, 6, 13, 3, 5, 8, 15, 16, 14, 6, 11, 6, 9, 5, 14, 4, 6, 11, 11, 17, 16, 11, 14, 4, 6, 7, 5, 17, 6, 13, 16, 9, 13, 13, 13, 7, 3, 0, 12, 5, 13, 0, 14, 4, 5, 1, 14, 3, 4, 6, 12, 1, 6, 17, 3, 13, 17, 3, 13, 17, 2, 6, 0, 14, 2, 7, 0, 9, 2, 5, 5, 13, 1, 13, 11, 17, 4, 8, 1, 8, 5, 2, 14, 0, 3, 12, 15, 12, 15, 1]);

const Expected: Int32Array = new Int32Array([0, 16, 103, 132, 166, 144, 142, 181, 99, 103, 97, 61, 107, 102, 86, 138, 72, 166, 153, 132, 107, 130, 207, 147, 156, 77, 55, 85, 109, 190, 130, 104, 104, 161, 141, 121, 120, 114, 163, 175, 92, 157, 77, 103, 179, 147, 85, 176, 108, 173, 122, 191, 138, 184, 82, 98, 109, 164, 76, 83, 134, 76, 147]);

function Solve(x: Int32Array): number {
    let prefix: Int32Array = new Int32Array(7);
    let dp: Int32Array = new Int32Array(36);
    (prefix[0] = 0);
    for (let i: number = 0; (i < 36); (i = ((i + 1) | 0))) {
        (dp[i] = 0);
    }
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (prefix[((i + 1) | 0)] = ((prefix[i] + x[i]) | 0));
    }
    for (let width: number = 2; (width <= 6); (width = ((width + 1) | 0))) {
        for (let lo: number = 0; (((lo + width) | 0) <= 6); (lo = ((lo + 1) | 0))) {
            let hi: number = ((((lo + width) | 0) - 1) | 0);
            let best: number = 32767;
            for (let mid: number = lo; (mid < hi); (mid = ((mid + 1) | 0))) {
                (best = (Math.min(best, ((dp[(((Math.imul(6, lo) | 0) + mid) | 0)] + dp[(((Math.imul(6, (((mid + 1) | 0))) | 0) + hi) | 0)]) | 0)) | 0));
            }
            (dp[(((Math.imul(6, lo) | 0) + hi) | 0)] = ((((best + prefix[((hi + 1) | 0)]) | 0) - prefix[lo]) | 0));
        }
    }
    return dp[5];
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
