const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 132, 64, 38, 7, 63, 50, 11, 137, 69, 110, 32, 107, 30, 44, 29, 29, 25, 105, 81, 79, 20, 60, 40, 94]);

const Expected: Int32Array = new Int32Array([0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9, 9, 20, 9, 6, 1, 9, 7, 1, 21, 11, 18, 5, 17, 5, 7, 5, 5, 4, 17, 12, 12, 3, 8, 6, 15]);

function Solve(x: Int32Array): number {
    let limit: number = x[0];
    let count: number = 0;
    for (let m: number = 2; ((((Math.imul(m, m) | 0) + 1) | 0) <= limit); (m = ((m + 1) | 0))) {
        for (let n: number = 1; ((n < m) && ((((Math.imul(m, m) | 0) + (Math.imul(n, n) | 0)) | 0) <= limit)); (n = ((n + 1) | 0))) {
            if (((((m & 1) | 0)) === (((n & 1) | 0)))) {
                continue;
            }
            let a: number = m;
            let b: number = n;
            while ((b !== 0)) {
                let r: number = ((a % b) | 0);
                (a = b);
                (b = r);
            }
            if ((a === 1)) {
                (count = ((count + 1) | 0));
            }
        }
    }
    return count;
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
