const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 1, 0, 0, 1, 0, 0, 4, 0, 0, 4, 0, 0, 0, 4, 4, 0, 0, 0, 2, 2, 4, 4, 4, ((-5) | 0), 4, 4, ((-2) | 0), ((-3) | 0), 3, 2, 0, ((-2) | 0), ((-2) | 0), ((-4) | 0), 2, 5, ((-5) | 0), 1, 2, 3, ((-3) | 0), ((-3) | 0), ((-3) | 0), 3, ((-2) | 0), ((-5) | 0), 0, 4, 5, 4, ((-1) | 0), 3, 2, 0, ((-3) | 0), ((-5) | 0), 4, 3, ((-1) | 0), 4, 5, 5, 2, ((-5) | 0), 0, ((-2) | 0), ((-3) | 0), 4, ((-5) | 0), 3, 3, ((-2) | 0), ((-1) | 0), ((-5) | 0), 3, 2, 2, 2, 2, 4, ((-1) | 0), 2, 1, 0, 0, 2, 1, ((-1) | 0), 5, 4, ((-4) | 0), 1, 5, ((-2) | 0), 4, ((-3) | 0), 5, ((-4) | 0), 3, 1, ((-3) | 0), 3, ((-4) | 0), ((-2) | 0), 0, ((-1) | 0), 5, 5, 5, 4, ((-2) | 0), 3, 4, ((-4) | 0), 5, ((-3) | 0), ((-5) | 0), 5, ((-1) | 0), ((-4) | 0), ((-5) | 0), 4, ((-4) | 0), 2, 3, 3, 5, ((-3) | 0), ((-1) | 0), 4, 1, 4, ((-5) | 0), 0, 5, ((-3) | 0), ((-5) | 0), 1, 4, ((-3) | 0), ((-3) | 0), ((-2) | 0), ((-2) | 0), ((-3) | 0), ((-2) | 0), ((-3) | 0), 2, ((-2) | 0), 1, 4, 1, 1, ((-3) | 0), ((-4) | 0), 1, ((-5) | 0), 5, ((-1) | 0), ((-4) | 0), ((-3) | 0), 1, ((-2) | 0), 1, ((-5) | 0), 2, 3, ((-4) | 0), 4, 4, ((-5) | 0), ((-3) | 0), 1, 4, ((-2) | 0), ((-3) | 0), ((-5) | 0), ((-2) | 0), 5, 1, 1, 3, 4, 2, ((-3) | 0), 2, 1, 4, ((-5) | 0), 1, 1, 2, 4, 2, 1, 0, ((-1) | 0), 3, 2, ((-1) | 0), 3, ((-1) | 0), ((-2) | 0), 2, 0, ((-1) | 0), 4, 1, ((-3) | 0), ((-1) | 0), ((-3) | 0), 1, 0, ((-2) | 0), ((-5) | 0)]);

const Expected: Int32Array = new Int32Array([0, 3, 3, 0, 22, 0, 6, 0, 0, 0, 27, 4, 6, 1, 0, 22, 1, 9, 3, 4, 0, 10, 28, 9, 0, 3, 12, 0, 7, 33, 5, 1, 1, 6, 6, 0]);

function Gcd(a: number, b: number): number {
    (a = (Math.abs(a) | 0));
    (b = (Math.abs(b) | 0));
    while ((b !== 0)) {
        let r: number = ((a % b) | 0);
        (a = b);
        (b = r);
    }
    return a;
}

function Solve(x: Int32Array): number {
    let u: number = ((x[2] - x[0]) | 0);
    let v: number = ((x[3] - x[1]) | 0);
    let w: number = ((x[4] - x[0]) | 0);
    let z: number = ((x[5] - x[1]) | 0);
    let area: number = (Math.abs((((Math.imul(u, z) | 0) - (Math.imul(v, w) | 0)) | 0)) | 0);
    if ((area === 0)) {
        return 0;
    }
    let boundary: number = ((((Gcd(u, v) + Gcd(((w - u) | 0), ((z - v) | 0))) | 0) + Gcd(w, z)) | 0);
    return (((((((area - boundary) | 0) + 2) | 0)) / 2) | 0);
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
