const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 1, 1, 0, 1, 1, 2, 1, 2, 1, 2, 1, 2, 2, 4, 1, 4, 1, 5, 4, 4, 8, 5, 2, 6, 3, 3, 7, 4, 4, 4, 2, 1, 6, 5, 8, 7, 3, 4, 7, 9, 6, 4, 2, 4, 4, 6, 0, 1, 1, 8, 0, 5, 2, 3, 3, 8, 3, 9, 8, 8, 0, 7, 1, 5, 1, 3, 5, 2, 5, 4, 8, 3, 4, 4, 4, 4, 2, 3, 7, 9, 2, 9, 3, 4, 3, 3, 4, 3, 8, 9, 1, 9, 8, 4, 5, 9, 8, 3, 2, 3, 4, 2, 2, 6, 7, 1, 0, 9, 1, 8, 5, 6, 3, 6, 2, 7, 1, 3, 6, 9, 4, 5, 2, 1, 7, 7, 7, 8, 6, 3, 5, 3, 0, 7, 0, 5, 8, 6, 0, 2, 7, 8, 8, 5, 8, 6, 7, 9, 5, 6, 1, 4, 5, 3, 2, 9, 3, 2, 2, 3, 5, 5, 5, 4, 1, 3, 5, 5, 7, 9, 1, 5, 1, 2, 1, 8, 7, 6, 4, 3, 8, 2, 6, 4, 7, 1, 8, 4, 2, 2, 0, 2, 1, 4, 5, 2, 0, 7, 4, 7, 8, 5, 7, 5, 2, 4, 5, 4, 3, 8, 7, 8, 8, 9, 7, 6, 3, 2, 2, 7, 2, 2, 4, 5, 3, 5, 7, 1, 7, 3, 1, 7, 6, 5, 4, 9, 0, 4, 5, 9, 4, 3, 8, 2, 1, 8, 0, 8, 0, 8, 3, 5, 8, 1, 3, 1, 1, 3, 5, 7, 7, 8, 2, 1, 0, 3]);

const Expected: Int32Array = new Int32Array([0, 0, ((-2) | 0), ((-1) | 0), 0, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, ((-2) | 0), 1, 1, 1, 1]);

function Solve(x: Int32Array): number {
    let p: number = x[0];
    let q: number = x[1];
    let r: number = x[2];
    let s: number = x[3];
    let g: number = (((Math.imul(p, s) | 0) - (Math.imul(r, q) | 0)) | 0);
    if (((g === 0) && (q === s))) {
        return ((-2) | 0);
    }
    return (Math.sign((((Math.imul(g, g) | 0) - 1) | 0)) | 0);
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
