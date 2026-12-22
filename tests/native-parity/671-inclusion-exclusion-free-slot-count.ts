const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 25, 25, 25, 25, 2, 3, 4, 5, 2, 2, 2, 3, 14, 18, 11, 13, 9, 14, 22, 15, 5, 19, 22, 17, 26, 15, 15, 13, 6, 7, 22, 24, 2, 13, 4, 21, 10, 25, 3, 7, 20, 13, 15, 4, 10, 23, 1, 11, 1, 11, 10, 26, 22, 11, 14, 4, 20, 10, 10, 19, 18, 25, 12, 8, 1, 18, 23, 23, 17, 7, 23, 23, 23, 19, 20, 3, 22, 19, 7, 17, 17, 22, 8, 7, 20, 17, 9, 19, 12, 5, 14, 2, 6, 17, 25, 2, 21, 22, 10, 17, 6, 19, 8, 1, 7, 5, 18, 15, 8, 24, 16, 22, 13, 19, 10, 16, 14, 6, 25, 10, 3, 13, 14, 15, 8, 14, 17, 13, 17, 21, 15, 25, 14, 7, 17, 4, 1, 11, 21, 3, 14, 6, 19, 15, 15, 4, 5, 18, 7, 4, 6, 23, 25, 8, 24, 18, 16, 2, 25, 6, 12, 18, 3, 17, 14, 24, 24, 15, 19, 22, 24, 18, 13, 22, 23, 10, 17, 22, 17, 8, 20, 21, 9, 13, 17, 14, 6, 1, 2, 12, 20, 6, 7, 8, 10, 16, 3, 18, 24, 8, 8, 23, 1, 14, 6, 10, 16, 26, 9, 20, 23, 2, 9, 25, 6, 15]);

const Expected: Int32Array = new Int32Array([0, 23, 7, 8, 18, 18, 16, 21, 16, 10, 12, 16, 0, 0, 15, 20, 19, 0, 18, 13, 17, 16, 18, 10, 11, 18, 0, 15, 20, 18, 17, 14, 18, 20, 14, 0, 17, 14, 12, 20, 12, 15, 21, 20, 18, 19, 18, 0, 12, 16, 14, 0, 17, 10, 18]);

function Gcd(a: number, b: number): number {
    while ((b !== 0)) {
        let r: number = ((a % b) | 0);
        (a = b);
        (b = r);
    }
    return a;
}

function Solve(x: Int32Array): number {
    let total: number = 23;
    for (let m: number = 1; (m < 16); (m = ((m + 1) | 0))) {
        let d: number = 1;
        let k: number = 0;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            if (((((m & (((1 << i) | 0))) | 0)) !== 0)) {
                (d = (Math.imul(((d / Gcd(d, x[i])) | 0), x[i]) | 0));
                (k = ((k + 1) | 0));
            }
        }
        let affected: number = ((23 / d) | 0);
        (total = ((total + (((((k & 1) | 0)) === 0) ? affected : ((-affected) | 0))) | 0));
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
