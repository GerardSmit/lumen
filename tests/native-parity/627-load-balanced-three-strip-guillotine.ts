const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 2, 1, 8, 2, 9, 6, 2, 9, 9, 1, 1, 9, 9, 4, 8, 0, 4, 1, 6, 0, 2, 8, 3, 1, 3, 3, 6, 3, 6, 8, 3, 2, 9, 4, 4, 3, 7, 4, 8, 10, 6, 4, 0, 5, 2, 8, 3, 6, 2, 5, 8, 3, 7, 1, 9, 3, 9, 8, 4, 10, 3, 0, 2, 8, 4, 4, 2, 9, 10, 3, 9, 1, 3, 1, 1, 3, 2, 4, 7, 1, 5, 7, 6, 3, 6, 2, 6, 10, 5, 9, 3, 1, 7, 9, 2, 9, 7, 1, 7, 0, 8, 7, 8, 5, 3, 2, 8, 1, 4, 5, 0, 1, 6, 6, 1, 10, 7, 10, 3, 10, 0, 2, 6, 0, 5, 3, 10, 3, 1, 6, 8, 9, 4, 5, 1, 0, 6, 1, 2, 3, 9, 8, 4, 5, 7, 9, 4, 10, 7, 8, 8, 5, 8, 3, 1, 10, 0, 10, 5, 8, 4, 1, 4, 10, 2, 0, 5, 1, 8, 5, 8, 6, 10, 3, 1, 9, 8, 4, 4, 10, 2, 4, 4, 8, 9, 3, 7, 9, 1, 3, 1, 1, 0, 8, 0, 3, 6, 3, 1, 7, 1, 1, 1, 8, 0, 6, 10, 3, 3, 3, 10, 10, 8, 9, 3, 5, 4, 9, 4, 10, 6, 6, 8, 1, 0, 0, 5, 10, 7, 8, 3, 5, 10, 9, 7, 3, 4, 4, 10, 6, 2, 6, 1, 4, 2, 4, 1, 5, 4, 2, 10, 1, 5, 7, 3, 2, 6, 9, 2, 8, 2, 9, 3, 9, 1, 3, 3, 0, 0, 0, 3, 3, 4, 4, 1, 3, 10, 1, 0, 4, 6, 6, 5, 2, 6, 10, 2, 6, 0, 0, 8, 0, 6, 2, 2, 4, 1, 6, 4, 1, 4, 6, 0, 10, 7, 2, 4, 2, 8, 1, 5, 6, 9, 9, 1, 2, 10, 7, 2, 10, 2, 2, 0, 8, 4, 1, 1, 4, 1]);

const Expected: Int32Array = new Int32Array([3, 11, 18, 8, 9, 13, 16, 9, 13, 13, 15, 9, 12, 14, 17, 15, 10, 17, 10, 14, 6, 17, 17, 13, 10, 19, 16, 19, 8, 9, 14, 18, 20, 15, 15, 11, 12, 15, 12, 3, 10, 16, 8, 7, 13, 18, 12, 8]);

function Solve(x: Int32Array): number {
    let prefix: Int32Array = new Int32Array(7);
    (prefix[0] = 0);
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (prefix[((i + 1) | 0)] = ((prefix[i] + x[i]) | 0));
    }
    let best: number = 65;
    for (let j: number = 2; (j < 6); (j = ((j + 1) | 0))) {
        let lo: number = (Math.max(1, ((j - x[6]) | 0)) | 0);
        let hi: number = ((j - 1) | 0);
        while ((lo < hi)) {
            let mid: number = ((lo + (((((hi - lo) | 0)) / 2) | 0)) | 0);
            if (((Math.imul(2, prefix[mid]) | 0) < prefix[j])) {
                (lo = ((mid + 1) | 0));
            }
            else {
                (hi = mid);
            }
        }
        for (let i: number = (Math.max(((lo - 1) | 0), (Math.max(1, ((j - x[6]) | 0)) | 0)) | 0); (i <= lo); (i = ((i + 1) | 0))) {
            let largest: number = (Math.max((Math.max(prefix[i], ((prefix[j] - prefix[i]) | 0)) | 0), ((prefix[6] - prefix[j]) | 0)) | 0);
            (best = (Math.min(best, largest) | 0));
        }
    }
    return best;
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
