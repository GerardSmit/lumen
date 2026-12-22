const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 1, 0, 2, 1, 3, 6, 1, 1, 4, 16, 11, 7, 5, 12, 28, 14, 7, 29, 7, 16, 19, 22, 17, 23, 9, 17, 21, 29, 8, 26, 25, 0, 18, 16, 25, 16, 30, 13, 15, 17, 20, 24, 14, 10, 28, 14, 29, 19, 25, 18, 14, 17, 7, 15, 15, 23, 25, 3, 30, 27, 8, 3, 30, 19, 16, 9, 13, 14, 2, 21, 12, 24, 10, 15, 14, 30, 3, 8, 7, 5, 14, 30, 11, 4, 11, 14, 3, 22, 3, 19, 6, 23, 2, 10, 4, 26, 7, 26, 19, 25, 6, 5, 10, 15, 9, 29, 10, 11, 26, 3, 26, 9, 14, 6, 3, 3, 5, 22, 19, 29, 19, 18, 23, 20, 25, 15, 30, 18, 21, 0, 15, 1, 9, 20, 8, 4, 15, 2, 30, 28, 3, 16, 4, 24, 15, 18, 8, 29, 22, 14, 2, 28, 23, 25, 28, 12, 18, 25, 6, 4, 25, 24, 21, 19, 20, 18, 28, 7, 25, 7, 8, 1, 5, 6, 26, 12, 18, 16, 11, 25, 12, 23, 3, 4, 23, 29, 19, 26, 26, 11, 0, 5, 22, 22, 15, 8, 24, 12, 5, 4, 17, 15, 30, 10, 27, 1, 29, 9, 25, 28, 11, 0, 5, 8, 9, 21, 11, 11, 19, 30, 28, 7, 5, 30, 13, 9, 22, 16, 14, 20, 4, 0, 29, 20, 29, 7, 17, 8, 30, 29, 17, 30, 14, 3, 27, 25]);

const Expected: Int32Array = new Int32Array([0, 10, 28, 157, 1682, 93, 293, 936, 159, 66, 216, 42, 183, 240, 3, 20, 74, 1507, 156, 208, 210, 91, 304, 245, 271, 50, 486, 1, 29, 143, 171, 101, 0, 310, 0, 1344, 61, 45, 45, 472, 59, 170, 22, 23, 177, 269, 44, 46, 0, 39, 28, 0, 435, 59, 61, 19, 31, 313, 17, 47, 805, 146]);

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let m: number = x[2];
    let n: number = x[3];
    let total: number = 0;
    for (; ; ) {
        if ((a >= m)) {
            (total = ((total + (((Math.imul((Math.imul((((n - 1) | 0)), n) | 0), (((a / m) | 0))) | 0) / 2) | 0)) | 0));
            (a = ((a % m) | 0));
        }
        if ((b >= m)) {
            (total = ((total + (Math.imul(n, (((b / m) | 0))) | 0)) | 0));
            (b = ((b % m) | 0));
        }
        let y: number = (((Math.imul(a, n) | 0) + b) | 0);
        if ((y < m)) {
            return total;
        }
        (n = ((y / m) | 0));
        (b = ((y % m) | 0));
        let swap: number = m;
        (m = a);
        (a = swap);
    }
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
