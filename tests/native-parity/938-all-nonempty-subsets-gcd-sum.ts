const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 12, 12, 12, 12, 12, 12, 2, 3, 5, 7, 11, 13, 2, 4, 8, 4, 6, 12, 5, 13, 4, 13, 9, 9, 10, 8, 14, 1, 5, 3, 13, 2, 15, 7, 5, 7, 10, 6, 5, 5, 4, 6, 7, 9, 14, 12, 1, 11, 6, 1, 13, 3, 15, 5, 12, 2, 12, 1, 1, 9, 11, 13, 2, 10, 14, 6, 10, 7, 1, 12, 8, 10, 3, 12, 11, 7, 1, 5, 6, 7, 5, 8, 13, 13, 1, 14, 10, 11, 3, 1, 9, 3, 7, 11, 2, 6, 4, 13, 10, 12, 12, 8, 5, 15, 13, 7, 13, 15, 10, 5, 1, 13, 5, 6, 12, 2, 11, 5, 12, 13, 4, 11, 9, 9, 10, 4, 6, 5, 9, 6, 11, 4, 8, 10, 6, 5, 15, 15, 5, 12, 14, 8, 5, 11, 10, 9, 6, 12, 15, 11, 10, 1, 1, 4, 14, 3, 6, 1, 5, 9, 13, 13, 11, 1, 7, 11, 2, 2, 7, 13, 12, 9, 4, 10, 8, 11, 3, 4, 13, 14, 2, 13, 5, 2, 1, 2, 13, 8, 3, 10, 1, 12, 12, 12, 1, 10, 9, 9, 15, 7, 15, 13, 2, 6, 7, 7, 4, 8, 10, 8, 9, 7, 14, 2, 6, 14, 7, 12, 10, 3, 11, 13, 4, 5, 1, 7, 1, 10, 14, 12, 13, 10, 9, 2, 7, 9, 13, 7, 5, 8, 6, 4, 15, 11, 15, 7, 9, 15, 5, 2, 8, 12, 5, 5, 11, 1, 11, 3, 2, 4, 13, 10, 15, 8, 10, 1, 3, 14, 6, 10, 13, 9, 4, 13, 6, 6, 8, 4, 15, 13, 12, 7, 15, 14, 8, 4, 10, 15, 12, 13, 4, 13, 1, 3, 15, 1, 12, 2, 13, 4, 5, 6, 14, 12, 12, 8, 2, 12, 7, 10, 2, 12, 13, 9, 9, 5, 13, 13, 12, 9, 1, 7, 9, 1, 5, 15, 2, 10, 14, 10, 4, 14, 2, 8, 11, 7, 15, 3, 8, 13, 9, 8, 1, 13, 7, 10, 9, 8]);

const Expected: Int32Array = new Int32Array([63, 756, 98, 176, 130, 106, 116, 124, 120, 112, 114, 124, 126, 98, 122, 98, 104, 172, 163, 114, 126, 118, 112, 180, 122, 152, 94, 118, 102, 120, 116, 86, 112, 150, 136, 130, 152, 116, 90, 130, 112, 136, 126, 107, 126, 122, 134, 130, 162, 120, 112, 168, 138, 175, 110, 172, 122, 128, 106]);

function Solve(x: Int32Array): number {
    let exact: Int32Array = new Int32Array(16);
    let sum: number = 0;
    for (let d: number = 15; (d >= 1); (d = ((d - 1) | 0))) {
        let multiples: number = 0;
        for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
            if ((((x[i] % d) | 0) === 0)) {
                (multiples = ((multiples + 1) | 0));
            }
        }
        let count: number = (((((1 << multiples) | 0)) - 1) | 0);
        for (let m: number = (Math.imul(2, d) | 0); (m < 16); (m = ((m + d) | 0))) {
            (count = ((count - exact[m]) | 0));
        }
        (exact[d] = count);
        (sum = ((sum + (Math.imul(d, count) | 0)) | 0));
    }
    return sum;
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
