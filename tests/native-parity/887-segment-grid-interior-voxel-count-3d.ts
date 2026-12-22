const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 1, 1, 2, 2, 2, 8, 6, 12, 0, 2, 2, 0, 6, 9, 5, 10, 12, 9, 7, 11, 8, 14, 11, 14, 3, 13, 0, 15, 10, 4, 12, 11, 0, 3, 4, 10, 15, 7, 5, 13, 0, 14, 4, 5, 15, 14, 1, 9, 11, 0, 1, 15, 14, 6, 10, 4, 1, 8, 14, 15, 12, 0, 5, 1, 13, 8, 3, 3, 12, 13, 9, 8, 6, 0, 7, 11, 1, 3, 14, 11, 2, 6, 5, 8, 14, 12, 8, 10, 4, 4, 3, 9, 15, 9, 11, 2, 10, 8, 3, 2, 8, 1, 8, 9, 10, 2, 2, 13, 3, 4, 14, 0, 3, 9, 2, 3, 8, 2, 5, 14, 4, 13, 13, 10, 6, 6, 15, 8, 10, 4, 8, 3, 3, 5, 2, 5, 14, 8, 12, 7, 7, 15, 15, 11, 14, 15, 1, 8, 10, 13, 14, 9, 7, 0, 11, 7, 5, 3, 2, 7, 8, 13, 4, 9, 14, 0, 2, 7, 6, 11, 15, 12, 13, 14, 3, 2, 2, 13, 6, 9, 5, 10]);

const Expected: Int32Array = new Int32Array([1, 1, 2, 16, 2, 12, 20, 25, 30, 28, 20, 22, 6, 26, 17, 20, 28, 19, 28, 16, 20, 24, 17, 10, 30, 12, 17, 26, 10, 28, 16, 12, 31, 16, 10, 16, 10, 18, 16, 10, 12, 28, 26, 24, 16, 7, 18, 22, 21, 38, 16, 34, 17, 13, 14, 24, 14, 22, 36, 16, 18, 18]);

function Gcd(a: number, b: number): number {
    while ((b !== 0)) {
        let r: number = ((a % b) | 0);
        (a = b);
        (b = r);
    }
    return a;
}

function Solve(x: Int32Array): number {
    let a: number = x[0];
    let b: number = x[1];
    let c: number = x[2];
    let d: number = 0;
    if ((a > 0)) {
        (d = ((d + ((a - 1) | 0)) | 0));
    }
    if ((b > 0)) {
        (d = ((d + ((b - 1) | 0)) | 0));
    }
    if ((c > 0)) {
        (d = ((d + ((c - 1) | 0)) | 0));
    }
    if (((a > 0) && (b > 0))) {
        (d = ((d - ((Gcd(a, b) - 1) | 0)) | 0));
    }
    if (((a > 0) && (c > 0))) {
        (d = ((d - ((Gcd(a, c) - 1) | 0)) | 0));
    }
    if (((b > 0) && (c > 0))) {
        (d = ((d - ((Gcd(b, c) - 1) | 0)) | 0));
    }
    if ((((a > 0) && (b > 0)) && (c > 0))) {
        (d = ((d + ((Gcd(Gcd(a, b), c) - 1) | 0)) | 0));
    }
    return ((d + 1) | 0);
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
