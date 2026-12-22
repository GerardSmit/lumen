const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 0, 1, 1, 1, 3, 1, 4, 1, 7, 1, 12, 2, 0, 2, 1, 2, 3, 2, 4, 2, 7, 2, 12, 4, 0, 4, 1, 4, 3, 4, 4, 4, 7, 4, 12, 6, 0, 6, 1, 6, 3, 6, 4, 6, 7, 6, 12, 8, 0, 8, 1, 8, 3, 8, 4, 8, 7, 8, 12, 9, 0, 9, 1, 9, 3, 9, 4, 9, 7, 9, 12, 10, 0, 10, 1, 10, 3, 10, 4, 10, 7, 10, 12, 12, 0, 12, 1, 12, 3, 12, 4, 12, 7, 12, 12, 16, 0, 16, 1, 16, 3, 16, 4, 16, 7, 16, 12, 8, 1, 25, 27, 46, 12, 28, 20, 2, 39, 39, 9, 3, 36, 37, 24, 34, 42, 38, 32, 14, 26, 13, 31, 5, 40, 39, 1, 41, 6, 30, 13, 32, 39, 34, 12, 24, 3, 48, 22, 34, 30, 28, 23, 19, 24, 7, 18, 34, 22, 16, 15, 37, 5, 29, 26, 39, 2, 45, 34, 45, 2, 35, 6, 8, 20, 45, 27, 19, 14, 45, 21, 6, 13, 5, 2, 20, 39, 42, 20, 6, 26]);

const Expected: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), 1, 2, 0, 0, 2, 0, 2, 2, 1, ((-2) | 0), ((-1) | 0), 1, 2, 4, 0, 0, ((-4) | 0), 0, ((-4) | 0), 6, 0, ((-3) | 0), 0, 0, ((-3) | 0), 4, 1, 1, ((-1) | 0), 1, ((-1) | 0), 4, 0, 0, ((-2) | 0), 0, 4, 8, 0, 0, 0, 0, 0, 0, 0, ((-1) | 0), ((-2) | 0), ((-1) | 0), ((-2) | 0), 2, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 4, 1, ((-1) | 0), ((-1) | 0), 0, ((-1) | 0), 0, 0, ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), 1, 0, 0, 1, ((-4) | 0), ((-6) | 0), ((-1) | 0), 3, 1, ((-1) | 0), 0, 1, ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let q: number = x[1];
    let total: number = 0;
    for (let d: number = 1; (d <= n); (d = ((d + 1) | 0))) {
        if (((((n % d) | 0) !== 0) || (((q % d) | 0) !== 0))) {
            continue;
        }
        let k: number = ((n / d) | 0);
        let mu: number = 1;
        for (let p: number = 2; ((Math.imul(p, p) | 0) <= k); (p = ((p + 1) | 0))) {
            if ((((k % p) | 0) !== 0)) {
                continue;
            }
            (k = ((k / p) | 0));
            (mu = ((-mu) | 0));
            if ((((k % p) | 0) === 0)) {
                (mu = 0);
                break;
            }
        }
        if ((k > 1)) {
            (mu = ((-mu) | 0));
        }
        (total = ((total + (Math.imul(d, mu) | 0)) | 0));
    }
    return total;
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
