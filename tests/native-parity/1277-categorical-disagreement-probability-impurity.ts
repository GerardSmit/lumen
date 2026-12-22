const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 0, 1, 2, 3, 4, 5, 0, 0, 4, 5, 3, 5, 5, 0, 3, 0, 4, 0, 3, 3, 2, 5, 3, 1, 0, 5, 2, 0, 2, 1, 3, 3, 2, 3, 3, 2, 4, 2, 5, 1, 2, 1, 0, 2, 2, 1, 0, 2, 2, 5, 2, 2, 2, 1, 4, 1, 1, 1, 1, 2, 1, 0, 2, 0, 5, 4, 4, 2, 1, 5, 3, 2, 4, 5, 1, 1, 2, 0, 0, 3, 1, 5, 5, 0, 1, 0, 1, 2, 1, 5, 5, 2, 4, 5, 2, 5, 4, 1, 0, 3, 2, 4, 2, 5, 2, 5, 4, 1, 3, 2, 3, 2, 3, 3, 0, 2, 2, 3, 1, 1, 2, 1, 1, 5, 1, 5, 1, 5, 1, 0, 4, 1, 2, 5, 0, 0, 5, 4, 0, 3, 2, 0, 3, 5, 3, 0, 0, 2, 0, 3, 5, 4, 5, 2, 2, 5, 3, 0, 0, 3, 5, 0, 3, 1, 1, 2, 3, 5, 1, 4, 2, 4, 1, 3, 3, 1, 3, 5, 4, 0, 2, 0, 1, 3, 2, 1, 1, 4, 0, 0, 5, 5, 5, 5, 1, 3, 0, 3, 0, 0, 0, 2, 2, 1, 5, 0, 0, 3, 1, 1, 2, 1, 2, 0, 2, 3, 1, 3, 0, 3, 3, 0, 3, 0, 4, 4, 1, 2, 0, 4, 2, 0, 3, 0, 5, 1, 2, 4, 3, 3, 1, 3, 1, 4, 2, 0, 4, 4, 0, 4, 5, 4, 1, 2, 3, 1, 1, 5, 4, 2, 3, 0, 3, 1, 5, 1, 3, 5, 5, 3, 3, 0, 1, 5, 3, 1, 5, 2, 3, 3, 2, 4, 1, 0, 2, 4, 2, 1, 0, 0, 1, 2, 4, 3, 3, 0, 3, 4, 2, 2, 0, 2, 0, 0, 1, 4, 3, 5, 2, 2, 4, 0, 1, 4, 3, 1, 4, 1, 2, 2, 5, 3, 0, 0, 2, 2, 0, 1, 1, 1, 5, 0, 4, 1, 1, 1, 0, 4, 2, 0, 1, 2, 3, 0, 4, 5, 2, 4, 4, 4, 3, 3, 4, 3, 5, 5, 2, 1, 1, 5, 1, 0, 4, 5, 0, 4]);

const Expected: Int32Array = new Int32Array([0, 66, 83, 72, 66, 66, 72, 44, 72, 61, 50, 50, 77, 77, 77, 72, 66, 61, 77, 72, 44, 72, 61, 66, 72, 72, 61, 61, 61, 72, 72, 77, 72, 72, 72, 61, 72, 66, 61, 77, 66, 77, 77, 50, 66, 77, 61, 72, 72, 72, 77, 72, 66, 77, 61, 72, 61, 66, 72, 77, 50, 61, 72]);

function Solve(x: Int32Array): number {
    let counts: Int32Array = new Int32Array(6);
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (counts[i] = 0);
    }
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (counts[x[i]] = ((counts[x[i]] + 1) | 0));
    }
    let same: number = 0;
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (same = ((same + (Math.imul(counts[i], counts[i]) | 0)) | 0));
    }
    return (((Math.imul(100, (((36 - same) | 0))) | 0) / 36) | 0);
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
