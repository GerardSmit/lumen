const Width: number = 7;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 0, 0, 1, 0, 1, 1, 1, 0, 0, 1, 1, 1, 1, 1, 0, 0, 1, 2, 1, 1, 1, 0, 0, 1, 3, 1, 1, 1, 0, 0, 1, 16, 1, 1, 1, 0, 0, 1, 30, 4, 2, 1, 4, 1, 7, 95, 5, 1, 1, 7, 3, 6, 17, 5, 8, 7, 6, 1, 0, 85, 1, 1, 2, 3, 7, 8, 13, 4, 4, 6, 1, 5, 8, 82, 3, 7, 2, 3, 4, 7, 80, 5, 7, 0, 0, 6, 1, 44, 2, 4, 5, 1, 4, 8, 14, 1, 1, 8, 3, 7, 3, 83, 0, 5, 2, 4, 3, 4, 85, 6, 2, 1, 5, 1, 3, 75, 6, 4, 1, 5, 0, 6, 44, 1, 2, 3, 7, 0, 2, 25, 4, 1, 7, 8, 5, 3, 60, 6, 5, 8, 7, 0, 5, 55, 5, 2, 6, 1, 8, 7, 0, 2, 0, 6, 8, 8, 5, 90, 1, 5, 3, 2, 0, 3, 2, 4, 1, 8, 6, 5, 4, 6, 6, 5, 5, 5, 6, 4, 42, 0, 6, 3, 5, 3, 7, 29, 3, 5, 2, 0, 4, 1, 13, 7, 1, 3, 7, 0, 6, 90, 2, 8, 4, 8, 5, 6, 18, 4, 0, 0, 4, 2, 5, 57, 4, 6, 5, 8, 0, 8, 93, 4, 7, 2, 5, 4, 1, 55, 6, 6, 7, 5, 8, 1, 98, 8, 3, 4, 8, 5, 8, 69, 8, 7, 5, 1, 6, 4, 52, 2, 2, 5, 4, 2, 4, 17, 7, 2, 3, 4, 4, 8, 54, 8, 5, 8, 8, 7, 3, 11, 3, 6, 8, 1, 7, 0, 95, 6, 2, 5, 8, 1, 5, 40, 5, 4, 4, 0, 2, 5, 49, 3, 2, 4, 0, 4, 8, 75, 3, 3, 4, 0, 8, 5, 65, 4, 6, 5, 7, 4, 7, 6, 5, 7, 8, 0, 4, 8, 11, 6, 8, 5, 8, 7, 0, 92, 6, 1, 0, 3, 7, 5, 27, 3, 0, 6, 5, 6, 7, 21, 6, 2, 7, 8, 5, 8, 86, 7, 2, 6, 8, 1, 1, 20, 8, 1, 1, 3, 2, 8, 81, 5, 3, 8, 5, 3, 4, 61, 7, 6, 5, 3, 4, 6, 54, 3, 1, 3, 8, 2, 1, 73, 6, 5, 2, 3, 0, 2, 5]);

const Expected: Int32Array = new Int32Array([0, 0, 1, 1, 46, 9, 73, 58, 40, 55, 23, 80, 45, 93, 80, 19, 70, 64, 100, 12, 26, 1, 12, 3, 10, 19, 33, 25, 56, 19, 44, 85, 15, 25, 62, 98, 38, 11, 8, 59, 16, 37, 61, 99, 44, 54, 96, 66, 15, 74, 14, 101, 68, 47, 84, 81]);

function Multiply(r: Int32Array, s: Int32Array, t: Int32Array): number {
    for (let i: number = 0; (i < 3); (i = ((i + 1) | 0))) {
        for (let j: number = 0; (j < 3); (j = ((j + 1) | 0))) {
            let sum: number = 0;
            for (let k: number = 0; (k < 3); (k = ((k + 1) | 0))) {
                (sum = ((sum + (Math.imul(r[(((Math.imul(3, i) | 0) + k) | 0)], s[(((Math.imul(3, k) | 0) + j) | 0)]) | 0)) | 0));
            }
            (t[(((Math.imul(3, i) | 0) + j) | 0)] = ((sum % 103) | 0));
        }
    }
    return 0;
}

function Solve(x: Int32Array): number {
    let result: Int32Array = new Int32Array(9);
    let mat: Int32Array = new Int32Array(9);
    let temp: Int32Array = new Int32Array(9);
    for (let i: number = 0; (i < 9); (i = ((i + 1) | 0))) {
        (result[i] = ((((i % 4) | 0) === 0) ? 1 : 0));
        (mat[i] = 0);
    }
    (mat[0] = x[0]);
    (mat[1] = x[1]);
    (mat[2] = x[2]);
    (mat[3] = 1);
    (mat[7] = 1);
    let n: number = x[6];
    if ((n < 2)) {
        return x[((3 + n) | 0)];
    }
    for ((n = ((n - 2) | 0)); (n > 0); (n = ((n / 2) | 0))) {
        if (((((n & 1) | 0)) !== 0)) {
            Multiply(result, mat, temp);
            for (let i: number = 0; (i < 9); (i = ((i + 1) | 0))) {
                (result[i] = temp[i]);
            }
        }
        Multiply(mat, mat, temp);
        for (let i: number = 0; (i < 9); (i = ((i + 1) | 0))) {
            (mat[i] = temp[i]);
        }
    }
    return ((((((((Math.imul(result[0], x[5]) | 0) + (Math.imul(result[1], x[4]) | 0)) | 0) + (Math.imul(result[2], x[3]) | 0)) | 0)) % 103) | 0);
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
