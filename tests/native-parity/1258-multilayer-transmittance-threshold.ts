const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 8, 1, 1, 1, 6, 1, 1, 1, 5, 0, 8, 2, 1, 5, 7, 2, 3, 4, 1, 2, 5, 1, 6, 1, 2, 7, 7, 7, 2, 4, 1, 5, 3, 7, 5, 1, 8, 6, 5, 7, 8, 5, 7, 3, 3, 0, 4, 3, 7, 2, 8, 6, 2, 5, 8, 8, 3, 4, 8, 5, 4, 4, 2, 4, 5, 8, 8, 0, 5, 6, 1, 3, 0, 7, 7, 1, 2, 2, 7, 2, 2, 7, 2, 7, 3, 5, 5, 3, 3, 5, 7, 1, 4, 3, 3, 8, 8, 6, 2, 3, 0, 5, 4, 7, 7, 4, 6, 6, 3, 5, 7, 0, 8, 5, 8, 4, 2, 0, 0, 2, 4, 7, 2, 5, 7, 8, 7, 2, 8, 8, 2, 0, 8, 0, 3, 7, 5, 0, 5, 4, 3, 7, 0, 3, 0, 6, 4, 4, 7, 3, 6, 2, 1, 8, 3, 5, 6, 3, 3, 3, 8, 1, 1, 5, 2, 7, 1, 6, 7, 7, 0, 5, 8, 6, 2, 5, 1, 5, 1, 7, 4, 1, 6, 2, 2, 6, 6, 3, 3, 8, 2, 8, 3, 4, 5, 4, 1, 0, 8, 2, 0, 1, 5, 1, 1, 0, 6, 1, 2, 0, 0, 2, 1, 6, 2, 8, 2, 6, 4, 2, 1, 4, 7, 8, 2, 1, 3, 4, 7, 2, 0, 2, 0]);

const Expected: Int32Array = new Int32Array([1, 0, ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, 1, ((-1) | 0), 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 1]);

function Solve(x: Int32Array): number {
    let transmitted: number = (Math.imul((Math.imul((((8 - x[0]) | 0)), (((8 - x[1]) | 0))) | 0), (((8 - x[2]) | 0))) | 0);
    return (Math.sign(((transmitted - (Math.imul(64, x[3]) | 0)) | 0)) | 0);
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
