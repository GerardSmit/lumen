const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 31, 31, 31, 31, 31, 0, 0, 31, 0, 0, 1, 2, 4, 8, 16, 8, 0, 0, 12, 0, 13, 8, 0, 0, 8, 1, 4, 28, 4, 8, 0, 0, 0, 0, 0, 1, 0, 24, 16, 10, 0, 17, 6, 16, 16, 0, 11, 16, 24, 17, 0, 0, 0, 0, 0, 8, 1, 2, 1, 1, 9, 0, 2, 5, 5, 16, 8, 18, 2, 8, 0, 0, 0, 0, 0, 3, 2, 16, 0, 4, 4, 14, 0, 0, 2, 24, 0, 13, 1, 0, 0, 0, 0, 0, 0, 18, 8, 27, 0, 8, 0, 3, 0, 1, 3, 4, 5, 14, 16, 8, 0, 0, 0, 0, 0, 0, 2, 4, 0, 0, 2, 16, 2, 4, 18, 16, 5, 2, 12, 21, 0, 0, 0, 0, 0, 0, 28, 4, 8, 2, 17, 9, 12, 0, 8, 8, 6, 15, 4, 3, 0, 0, 0, 0, 0, 3, 3, 8, 0, 4, 6, 0, 10, 17, 1, 16, 2, 0, 1, 20, 0, 0, 0, 0, 0, 4, 1, 24, 0, 2, 0, 0, 9, 0, 4, 0, 2, 25, 1, 28, 0, 0, 0, 0, 0, 2, 2, 0, 0, 4, 0, 0, 11, 8, 0, 0, 17, 18, 0, 16, 0, 0, 0, 0, 0, 10, 2, 1, 2, 0, 16, 15, 6, 0, 0, 16, 1, 21, 0, 2, 0, 0, 0, 0, 0, 0, 3, 4, 1, 1, 0, 0, 16, 0, 17, 0, 6, 0, 11, 8, 0, 0, 0, 0, 0, 16, 18, 10, 18, 24, 2, 9, 0, 21, 8, 12, 4, 14, 3, 25, 0, 0, 0, 0, 0, 2, 7, 2, 10, 4, 17, 13, 18, 1, 0, 10, 18, 12, 1, 4, 0, 0, 0, 0, 0, 0, 16, 9, 0, 13, 13, 2, 0, 20, 8]);

const Expected: Int32Array = new Int32Array([10, 0, 0, 0, 5, 2, 1, 10, 2, 4, 1, 10, 3, 2, 1, 10, 4, 1, 3, 10, 1, 3, 2, 10, 6, 2, 1, 10, 3, 2, 0, 10, 2, 2, 3, 10, 3, 5, 2, 10, 5, 4, 2, 10, 2, 0, 2, 10, 4, 5, 3, 10, 0, 2, 0, 10, 0, 0, 2, 10, 1, 1]);

function Place(x: Int32Array, row: number, columns: number, left: number, right: number): number {
    if ((row === 5)) {
        return 1;
    }
    let open: number = ((31 & ((~(((((((columns | left) | 0) | right) | 0) | x[row]) | 0))) | 0)) | 0);
    let sum: number = 0;
    while ((open !== 0)) {
        let slot: number = ((open & ((-open) | 0)) | 0);
        (open = ((open - slot) | 0));
        (sum = ((sum + Place(x, ((row + 1) | 0), ((columns | slot) | 0), (((((left | slot) | 0)) << 1) | 0), (((((right | slot) | 0)) >> 1) | 0))) | 0));
    }
    return sum;
}

function Solve(x: Int32Array): number {
    return Place(x, 0, 0, 0, 0);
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
