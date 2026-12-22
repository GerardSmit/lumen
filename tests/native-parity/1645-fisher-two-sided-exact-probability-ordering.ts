const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 1, 4, 0, 0, 4, 1, 1, 0, 2, 0, 2, 2, 4, 1, 0, 2, 2, 0, 2, 0, 3, 1, 1, 2, 0, 2, 2, 2, 4, 0, 3, 2, 0, 0, 1, 1, 0, 2, 4, 4, 4, 3, 0, 0, 1, 3, 3, 0, 1, 3, 2, 3, 1, 3, 2, 2, 0, 3, 0, 1, 3, 2, 2, 2, 2, 2, 0, 4, 3, 1, 0, 1, 2, 0, 4, 2, 2, 2, 2, 2, 1, 0, 1, 3, 1, 4, 2, 1, 0, 3, 4, 0, 0, 1, 2, 3, 1, 4, 4, 0, 4, 4, 4, 4, 3, 4, 4, 3, 0, 0, 0, 3, 0, 2, 0, 1, 0, 3, 3, 4, 3, 2, 0, 2, 1, 4, 3, 4, 2, 2, 4, 3, 1, 1, 0, 1, 4, 1, 2, 0, 2, 1, 3, 3, 3, 0, 0, 3, 0, 1, 0, 2, 2, 2, 0, 1, 3, 2, 4, 4, 1, 4, 0, 2, 0, 0, 2, 4, 0, 0, 1, 4, 0, 0, 3, 0, 3, 2, 1, 1, 0, 3, 2, 1, 3, 4, 1, 4, 1, 2, 3, 3, 3, 4, 2, 2, 4, 3, 1, 1, 3, 3, 2, 4, 0, 2, 3, 3, 2, 1, 1, 4, 4, 4, 4, 0, 3, 4, 0, 4, 0, 1, 3, 4, 1, 1, 2, 0, 0, 1, 0, 2, 0, 1, 0, 3, 0, 1, 0, 0, 0, 1, 4, 4, 0, 0, 3, 0, 4, 3, 4, 2, 3, 1, 0, 0, 2]);

const Expected: Int32Array = new Int32Array([1024, 1024, 29, 1024, 1024, 1024, 1024, 1024, 1024, 102, 1024, 642, 256, 1024, 1024, 1024, 146, 1024, 512, 1024, 438, 1024, 409, 1024, 1024, 497, 213, 1024, 242, 1024, 1024, 1024, 1024, 1024, 536, 341, 1024, 585, 1024, 1024, 409, 248, 1024, 68, 204, 1024, 1024, 536, 1024, 1024, 580, 497, 455, 1024, 1024, 242, 1024, 211, 1024, 1024, 1024, 1024, 48, 1024, 1024, 341]);

function Choose(n: number, k: number): number {
    let sum: number = 1;
    for (let i: number = 1; (i <= k); (i = ((i + 1) | 0))) {
        (sum = (((Math.imul(sum, (((((n - i) | 0) + 1) | 0))) | 0) / i) | 0));
    }
    return sum;
}

function Solve(x: Int32Array): number {
    let total: number = ((((((x[0] + x[1]) | 0) + x[2]) | 0) + x[3]) | 0);
    let top: number = ((x[0] + x[1]) | 0);
    let left: number = ((x[0] + x[2]) | 0);
    let rank: number = (Math.imul(Choose(left, x[0]), Choose(((total - left) | 0), x[1])) | 0);
    let p: number = 0;
    let q: number = 0;
    for (let k: number = (Math.max(0, ((((top + left) | 0) - total) | 0)) | 0); (k <= (Math.min(top, left) | 0)); (k = ((k + 1) | 0))) {
        let value: number = (Math.imul(Choose(left, k), Choose(((total - left) | 0), ((top - k) | 0))) | 0);
        (q = ((q + value) | 0));
        if ((value <= rank)) {
            (p = ((p + value) | 0));
        }
    }
    return (((Math.imul(1024, p) | 0) / q) | 0);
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
