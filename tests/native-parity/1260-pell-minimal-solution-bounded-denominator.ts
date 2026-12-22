const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]);

const Expected: Int32Array = new Int32Array([770, 513, ((-1) | 0), 2308, 1282, 2051, 769, ((-1) | 0), 4870, 2563, 1794, ((-1) | 0), 3844, 1025, ((-1) | 0), 8456, 4356, 43559, 2306, 14092, 50474, 6149, 1281, ((-1) | 0), 13066, 6661, 32536, ((-1) | 0), 2818]);

function Solve(x: Int32Array): number {
    let d: number = x[0];
    let root: number = 1;
    while (((Math.imul((((root + 1) | 0)), (((root + 1) | 0))) | 0) <= d)) {
        (root = ((root + 1) | 0));
    }
    if (((Math.imul(root, root) | 0) === d)) {
        return ((-1) | 0);
    }
    let m: number = 0;
    let den: number = 1;
    let k: number = root;
    let n0: number = 1;
    let n1: number = k;
    let y0: number = 0;
    let y1: number = 1;
    while ((y1 <= 150)) {
        if (((((Math.imul(n1, n1) | 0) - (Math.imul((Math.imul(d, y1) | 0), y1) | 0)) | 0) === 1)) {
            return (((Math.imul(256, n1) | 0) + y1) | 0);
        }
        (m = (((Math.imul(den, k) | 0) - m) | 0));
        (den = (((((d - (Math.imul(m, m) | 0)) | 0)) / den) | 0));
        (k = (((((root + m) | 0)) / den) | 0));
        let n: number = (((Math.imul(n1, k) | 0) + n0) | 0);
        let y: number = (((Math.imul(y1, k) | 0) + y0) | 0);
        (n0 = n1);
        (n1 = n);
        (y0 = y1);
        (y1 = y);
    }
    return ((-1) | 0);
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
