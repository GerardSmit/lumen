const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 1, 1, 2, 1, 3, 1, 4, 1, 36, 1, 49, 1, 60, 1, 0, 3, 1, 3, 2, 3, 3, 3, 4, 3, 36, 3, 49, 3, 60, 3, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 36, 7, 49, 7, 60, 7, 0, 9, 1, 9, 2, 9, 3, 9, 4, 9, 36, 9, 49, 9, 60, 9, 0, 15, 1, 15, 2, 15, 3, 15, 4, 15, 36, 15, 49, 15, 60, 15, 0, 21, 1, 21, 2, 21, 3, 21, 4, 21, 36, 21, 49, 21, 60, 21, 0, 35, 1, 35, 2, 35, 3, 35, 4, 35, 36, 35, 49, 35, 60, 35, 0, 49, 1, 49, 2, 49, 3, 49, 4, 49, 36, 49, 49, 49, 60, 49, 48, 23, 41, 35, 17, 31, 32, 43, 39, 69, 54, 23, 18, 25, 25, 67, 45, 69, 17, 5, 13, 29, 59, 19, 43, 25, 52, 15, 1, 35, 34, 55, 8, 11, 62, 23, 79, 3, 17, 61, 62, 13, 78, 69, 77, 17, 17, 17, 27, 9, 17, 53, 22, 7, 2, 55, 75, 27, 18, 7]);

const Expected: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 1, 1, 0, 1, ((-1) | 0), 0, 1, 0, 1, 0, 0, 1, 1, ((-1) | 0), 1, 1, 0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 0, 1, 1, 0, 1, 0, 1, 0, 0, 1, ((-1) | 0), 0, 1, 0, 0, 0, 0, 1, ((-1) | 0), 1, 1, 1, 0, 0, 0, 1, 1, 1, 1, 1, 0, 1, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, 1, 1, 1, 0, ((-1) | 0), 1, ((-1) | 0), 1, ((-1) | 0), 1, 1, ((-1) | 0), 1, 1, ((-1) | 0), 1, 0, 1, 0, 0, 1, 1, 1, 0, 1]);

function Solve(x: Int32Array): number {
    let a: number = ((x[0] % x[1]) | 0);
    let n: number = x[1];
    let s: number = 1;
    while ((a > 0)) {
        while (((((a & 1) | 0)) === 0)) {
            (a = ((a / 2) | 0));
            if ((((((n & 7) | 0)) === 3) || ((((n & 7) | 0)) === 5))) {
                (s = ((-s) | 0));
            }
        }
        if ((((((a & 3) | 0)) === 3) && ((((n & 3) | 0)) === 3))) {
            (s = ((-s) | 0));
        }
        let k: number = ((n % a) | 0);
        (n = a);
        (a = k);
    }
    return ((n === 1) ? s : 0);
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
