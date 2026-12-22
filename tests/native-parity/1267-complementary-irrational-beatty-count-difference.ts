const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 161, 99, 118, 71, 129, 154, 173, 138, 123, 143, 80, 160, 178, 97, 189, 145, 133, 92, 184, 143, 65, 137, 172, 88, 126, 78, 132, 53, 159, 98, 90, 185, 165, 150, 92, 153, 103, 168]);

const Expected: Int32Array = new Int32Array([0, 1, 2, 1, 2, 3, 2, 3, 4, 5, 4, 5, 6, 5, 6, 7, 8, 7, 8, 9, 8, 9, 10, 9, 10, 11, 12, 11, 12, 13, 12, 13, 14, 15, 14, 15, 16, 15, 16, 17, 16, 17, 18, 19, 18, 19, 20, 19, 20, 21, 22, 67, 41, 50, 29, 53, 64, 73, 58, 51, 59, 34, 66, 74, 41, 79, 61, 55, 38, 76, 59, 27, 57, 72, 36, 52, 32, 56, 23, 67, 42, 38, 77, 69, 62, 38, 63, 43, 70]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let value: number = (((Math.imul((((n + 1) | 0)), (((n + 1) | 0))) | 0) / 2) | 0);
    let lo: number = 0;
    let hi: number = ((n + 1) | 0);
    while ((lo < hi)) {
        let m: number = (((((((lo + hi) | 0) + 1) | 0)) / 2) | 0);
        if (((Math.imul(m, m) | 0) <= value)) {
            (lo = m);
        }
        else {
            (hi = ((m - 1) | 0));
        }
    }
    return (((Math.imul(2, lo) | 0) - n) | 0);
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
