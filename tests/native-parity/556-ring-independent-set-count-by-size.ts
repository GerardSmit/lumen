const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([3, 0, 3, 1, 3, 2, 3, 3, 4, 0, 4, 1, 4, 2, 4, 3, 4, 4, 5, 0, 5, 1, 5, 2, 5, 3, 5, 4, 5, 5, 6, 0, 6, 1, 6, 2, 6, 3, 6, 4, 6, 5, 6, 6, 7, 0, 7, 1, 7, 2, 7, 3, 7, 4, 7, 5, 7, 6, 7, 7, 8, 0, 8, 1, 8, 2, 8, 3, 8, 4, 8, 5, 8, 6, 8, 7, 8, 8, 9, 0, 9, 1, 9, 2, 9, 3, 9, 4, 9, 5, 9, 6, 9, 7, 9, 8, 9, 9, 10, 0, 10, 1, 10, 2, 10, 3, 10, 4, 10, 5, 10, 6, 10, 7, 10, 8, 10, 9, 10, 10, 11, 0, 11, 1, 11, 2, 11, 3, 11, 4, 11, 5, 11, 6, 11, 7, 11, 8, 11, 9, 11, 10, 11, 11, 12, 0, 12, 1, 12, 2, 12, 3, 12, 4, 12, 5, 12, 6, 12, 7, 12, 8, 12, 9, 12, 10, 12, 11, 12, 12]);

const Expected: Int32Array = new Int32Array([1, 3, 0, 0, 1, 4, 2, 0, 0, 1, 5, 5, 0, 0, 0, 1, 6, 9, 2, 0, 0, 0, 1, 7, 14, 7, 0, 0, 0, 0, 1, 8, 20, 16, 2, 0, 0, 0, 0, 1, 9, 27, 30, 9, 0, 0, 0, 0, 0, 1, 10, 35, 50, 25, 2, 0, 0, 0, 0, 0, 1, 11, 44, 77, 55, 11, 0, 0, 0, 0, 0, 0, 1, 12, 54, 112, 105, 36, 2, 0, 0, 0, 0, 0, 0]);

function Solve(x: Int32Array): number {
    let total: number = 0;
    for (let first: number = 0; (first < 2); (first = ((first + 1) | 0))) {
        let off: Int32Array = new Int32Array(13);
        let on: Int32Array = new Int32Array(13);
        for (let k: number = 0; (k <= x[1]); (k = ((k + 1) | 0))) {
            (off[k] = 0);
            (on[k] = 0);
        }
        if ((first === 0)) {
            (off[0] = 1);
        }
        else {
            if ((x[1] >= 1)) {
                (on[1] = 1);
            }
        }
        for (let i: number = 1; (i < x[0]); (i = ((i + 1) | 0))) {
            for (let k: number = x[1]; (k >= 0); (k = ((k - 1) | 0))) {
                let newOn: number = ((k > 0) ? off[((k - 1) | 0)] : 0);
                (off[k] = ((off[k] + on[k]) | 0));
                (on[k] = newOn);
            }
        }
        (total = ((total + off[x[1]]) | 0));
        if ((first === 0)) {
            (total = ((total + on[x[1]]) | 0));
        }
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
