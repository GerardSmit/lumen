const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 9, 0, 0, 1, 4, 4, 1, 2, 4, 0, 4, 0, 7, ((-5) | 0), 4, 4, 1, 0, 10, 0, 7, 5, 10, 5, 19, ((-1) | 0), 9, 4, 26, 5, 5, 4, 4, 4, 5, 5, 21, 5, 6, 5, 10, ((-3) | 0), 2, 0, 30, ((-2) | 0), 8, 1, 39, ((-5) | 0), 11, 0, 25, 4, 5, 5, 25, 4, 10, 5, 6, ((-3) | 0), 1, 1, 6, 5, 4, 0, 39, ((-2) | 0), 6, 2, 30, ((-3) | 0), 5, 0, 16, 0, 2, 3, 27, 1, 4, 3, 15, ((-2) | 0), 0, 2, 9, ((-4) | 0), 7, 3, 10, ((-2) | 0), 3, 0, 13, 2, 4, 5, 12, 3, 1, 3, 1, ((-2) | 0), 1, 4, 4, ((-1) | 0), 5, 4, 13, ((-2) | 0), 7, 4, 1, 4, 10, 5, 26, ((-1) | 0), 5, 5, 29, ((-4) | 0), 1, 1, 28, ((-2) | 0), 0, 4, 17, ((-1) | 0), 2, 3, 7, ((-4) | 0), 1, 2, 27, ((-1) | 0), 11, 3, 35, 1, 2, 2, 7, ((-5) | 0), 8, 4, 36, 1, 2, 2, 29, ((-4) | 0), 11, 3, 6, ((-4) | 0), 7, 2, 8, ((-5) | 0), 4, 2, 12, ((-2) | 0), 8, 5, 19, 3, 5, 2, 24, ((-1) | 0), 3, 4, 18, ((-1) | 0), 0, 3, 11, 4, 2, 2, 17, 3, 9, 2, 30, 5, 3, 5, 31, 4, 5, 4, 27, ((-1) | 0), 3, 0, 34, ((-3) | 0), 6, 5, 0, 2, 0, 0, 35, 2, 5, 4, 19, 1, 5, 2, 39, ((-1) | 0), 1, 0, 8, 2, 8, 3, 38, 4, 0, 1, 23, ((-2) | 0), 1, 5, 14, ((-2) | 0), 7, 5, 25, ((-4) | 0), 3, 0, 4, 4, 5, 2, 37, 4, 1, 1, 20, 1, 7, 0]);

const Expected: Int32Array = new Int32Array([12, 4, 3, 12, 1, 0, 0, 2, 4, 0, 3, 3, 4, 6, 3, 3, 2, 12, 4, 9, 3, 3, 3, 1, 4, 2, 3, 1, 0, 2, 0, 2, 4, 3, 3, 2, 3, 5, 0, 5, 2, 0, 1, 1, 4, 3, 3, 4, 3, 3, 4, 12, 3, 12, 4, 3, 12, 1, 9, 2, 2, 6, 0, 9, 12]);

function Solve(x: Int32Array): number {
    let supply: number = x[0];
    let demand: number = x[2];
    let growth: number = x[3];
    let change: number = growth;
    for (let i: number = 0; (i < 12); (i = ((i + 1) | 0))) {
        if ((supply < demand)) {
            return i;
        }
        (supply = ((supply + x[1]) | 0));
        (demand = ((demand + change) | 0));
        (change = ((change + (Math.imul(2, growth) | 0)) | 0));
    }
    return 12;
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
