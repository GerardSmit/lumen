const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 9, 16, 25, 400, 429, 96, 262, 16, 156, 101, 269, 26, 226, 341, 243, 271, 316, 56, 181, 101, 359, 82, 404, 320, 111, 311, 297, 37, 314, 324, 419, 118, 351, 360, 128, 1, 269, 299, 311, 241, 346, 228, 396, 76, 172, 132, 310, 422, 324, 428, 183, 393, 257, 130, 156, 63, 177, 428, 56, 213, 89, 327, 163, 41]);

const Expected: Int32Array = new Int32Array([0, 1, 2, 3, 3, 4, 6, 11, 16, 243, 261, 60, 161, 11, 95, 62, 166, 17, 140, 209, 150, 167, 193, 34, 110, 62, 219, 51, 246, 196, 70, 191, 181, 24, 193, 199, 256, 74, 213, 219, 78, 1, 166, 183, 191, 150, 211, 141, 240, 47, 104, 81, 190, 258, 199, 260, 112, 238, 158, 80, 95, 39, 107, 260, 34, 131, 56, 201, 100, 27]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let count: number = 0;
    for (let d: number = 1; ((Math.imul(d, d) | 0) <= n); (d = ((d + 1) | 0))) {
        let k: number = d;
        let sign: number = 1;
        for (let p: number = 2; ((Math.imul(p, p) | 0) <= k); (p = ((p + 1) | 0))) {
            if ((((k % p) | 0) !== 0)) {
                continue;
            }
            (k = ((k / p) | 0));
            if ((((k % p) | 0) === 0)) {
                (sign = 0);
                break;
            }
            (sign = ((-sign) | 0));
        }
        if ((k > 1)) {
            (sign = ((-sign) | 0));
        }
        (count = ((count + (Math.imul(sign, (((n / ((Math.imul(d, d) | 0))) | 0))) | 0)) | 0));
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
