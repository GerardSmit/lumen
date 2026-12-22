const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([3, 0, 3, 1, 3, 2, 3, 3, 3, 4, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4]);

const Expected: Int32Array = new Int32Array([2, 0, 0, 0, 2, 4, 4, 4, 4, 4, 16, 16, 16, 16, 16, 80, 72, 72, 72, 72, 464, 256, 464, 442, 442]);

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(128);
    for (let i: number = 0; (i < (((1 << x[0]) | 0))); (i = ((i + 1) | 0))) {
        (ways[i] = 0);
    }
    (ways[0] = 1);
    for (let mask: number = 0; (mask < (((((1 << x[0]) | 0)) - 1) | 0)); (mask = ((mask + 1) | 0))) {
        if ((ways[mask] === 0)) {
            continue;
        }
        let row: number = 0;
        for (let bits: number = mask; (bits !== 0); (bits = ((bits & ((bits - 1) | 0)) | 0))) {
            (row = ((row + 1) | 0));
        }
        for (let col: number = 0; (col < x[0]); (col = ((col + 1) | 0))) {
            if ((((col !== row) && ((((((col + row) | 0)) % 5) | 0) !== x[1])) && ((((mask & (((1 << col) | 0))) | 0)) === 0))) {
                (ways[((mask | (((1 << col) | 0))) | 0)] = ((ways[((mask | (((1 << col) | 0))) | 0)] + ways[mask]) | 0));
            }
        }
    }
    return ways[(((((1 << x[0]) | 0)) - 1) | 0)];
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
