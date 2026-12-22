const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([2, 0, 2, 1, 2, 2, 3, 0, 3, 1, 3, 2, 3, 3, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7]);

const Expected: Int32Array = new Int32Array([0, 8, 0, 0, 24, 24, 0, 0, 48, 192, 48, 0, 0, 80, 720, 720, 80, 0, 0, 120, 1920, 4320, 1920, 120, 0, 0, 168, 4200, 16800, 16800, 4200, 168, 0]);

function Choose(n: number, k: number): number {
    let c: number = 1;
    for (let i: number = 1; (i <= k); (i = ((i + 1) | 0))) {
        (c = (((Math.imul(c, (((((n - i) | 0) + 1) | 0))) | 0) / i) | 0));
    }
    return c;
}

function Solve(x: Int32Array): number {
    let n: number = x[0];
    let k: number = x[1];
    let count: number = 0;
    for (let shared: number = (Math.max(0, (((Math.imul(2, k) | 0) - n) | 0)) | 0); (shared <= k); (shared = ((shared + 1) | 0))) {
        let distance: number = (Math.imul(2, (((k - shared) | 0))) | 0);
        (count = ((count + (Math.imul((Math.imul((Math.imul(Choose(k, shared), Choose(((n - k) | 0), ((k - shared) | 0))) | 0), distance) | 0), distance) | 0)) | 0));
    }
    return (Math.imul(Choose(n, k), count) | 0);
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
