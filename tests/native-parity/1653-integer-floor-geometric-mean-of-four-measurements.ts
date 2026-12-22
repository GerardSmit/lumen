const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 5, 10, 12, 12, 12, 12, 12, 12, 4, 2, 2, 13, 2, 14, 13, 0, 0, 9, 4, 6, 8, 10, 12, 4, 7, 0, 12, 12, 11, 1, 1, 6, 11, 10, 2, 5, 2, 0, 11, 3, 5, 5, 7, 11, 9, 12, 13, 8, 1, 13, 13, 6, 0, 2, 0, 4, 8, 14, 12, 4, 1, 11, 3, 12, 6, 4, 12, 8, 12, 11, 10, 14, 3, 1, 1, 7, 2, 9, 10, 6, 3, 5, 8, 4, 9, 9, 6, 13, 0, 10, 0, 13, 1, 10, 14, 14, 11, 14, 4, 1, 3, 13, 2, 8, 14, 14, 0, 9, 5, 12, 1, 0, 5, 7, 10, 0, 10, 14, 11, 6, 8, 5, 10, 5, 11, 3, 7, 9, 6, 0, 1, 14, 3, 10, 10, 1, 6, 6, 13, 11, 2, 0, 0, 12, 9, 11, 11, 5, 12, 2, 12, 8, 8, 8, 9, 4, 4, 1, 7, 7, 12, 2, 7, 9, 3, 13, 12, 12, 10, 2, 4, 4, 3, 1, 4, 3, 14, 14, 7, 4, 10, 5, 2, 10, 2, 8, 8, 7, 3, 13, 3, 2, 0, 14, 10, 1, 0, 1, 10, 0, 2, 7, 8, 5, 4, 4, 12, 9, 4, 3, 13, 0, 0, 13, 12, 2, 4, 2, 12, 9, 3, 0, 0, 1, 5, 8, 11, 4, 2, 4, 6, 11, 4, 5, 6, 13, 11, 8, 5, 4, 12, 0, 13, 14, 4, 2, 2, 5, 14, 7, 14]);

const Expected: Int32Array = new Int32Array([0, 1, 2, 6, 12, 3, 8, 0, 8, 0, 3, 6, 0, 4, 11, 6, 0, 8, 3, 7, 10, 2, 5, 5, 6, 0, 6, 9, 2, 0, 4, 0, 0, 6, 5, 0, 8, 4, 0, 10, 6, 8, 3, 5, 8, 5, 2, 8, 4, 5, 5, 0, 0, 0, 5, 6, 0, 3, 0, 4, 3, 6, 8, 0, 3, 9]);

function Solve(x: Int32Array): number {
    let prod: number = (Math.imul((Math.imul((Math.imul(x[0], x[1]) | 0), x[2]) | 0), x[3]) | 0);
    let lo: number = 0;
    let hi: number = 14;
    while ((lo < hi)) {
        let k: number = (((((((lo + hi) | 0) + 1) | 0)) / 2) | 0);
        let d: number = (Math.imul(k, k) | 0);
        if (((Math.imul(d, d) | 0) <= prod)) {
            (lo = k);
        }
        else {
            (hi = ((k - 1) | 0));
        }
    }
    return lo;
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
