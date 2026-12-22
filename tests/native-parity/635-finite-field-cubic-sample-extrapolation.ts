const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 1, 1, 0, 0, 1, 1, 1, 1, 0, 1, 1, 1, 2, 0, 1, 1, 1, 3, 0, 1, 1, 1, 4, 0, 1, 1, 1, 5, 0, 1, 1, 1, 6, 0, 4, 2, 5, 0, 4, 0, 2, 6, 1, 0, 6, 5, 6, 2, 4, 4, 2, 3, 0, 2, 1, 2, 4, 4, 6, 0, 1, 0, 0, 0, 0, 0, 4, 0, 1, 3, 2, 6, 1, 4, 6, 2, 6, 2, 5, 4, 1, 5, 0, 4, 2, 2, 3, 4, 0, 2, 4, 0, 5, 1, 1, 5, 2, 2, 1, 4, 4, 3, 0, 1, 4, 0, 3, 1, 4, 5, 1, 6, 6, 3, 0, 4, 6, 1, 0, 1, 0, 0, 5, 2, 6, 5, 1, 4, 5, 0, 6, 0, 1, 2, 5, 1, 6, 0, 2, 6, 4, 3, 4, 4, 0, 5, 2, 3, 0, 4, 6, 6, 5, 1, 2, 2, 0, 4, 1, 1, 3, 1, 5, 6, 5, 5, 6, 2, 6, 2, 4, 6, 0, 5, 1, 6, 6, 6, 1, 2, 4, 1, 1, 6, 5, 2, 2, 3, 5, 1, 0, 2, 5, 0, 2, 3, 1, 6, 3, 5, 0, 5, 6, 5, 6, 5, 0, 6, 5, 6, 6, 4, 2, 4, 0, 5, 4, 2, 0, 3, 3, 2, 4, 5, 4, 3, 6, 6, 5, 6, 0, 0, 4, 1, 0, 4, 0, 2, 5, 3, 5, 4, 2, 0, 0, 1, 3, 4, 0, 6, 3, 3, 3, 3, 3, 4, 0, 2, 1, 1, 5, 3, 1, 3, 3, 4, 1, 1, 6, 2, 3, 5, 6, 2, 3, 3, 0, 1, 0, 6, 4, 6, 0]);

const Expected: Int32Array = new Int32Array([0, 1, 1, 1, 2, 5, 4, 0, 0, 5, 4, 6, 6, 0, 3, 2, 5, 4, 6, 5, 1, 4, 5, 0, 1, 3, 0, 2, 3, 2, 0, 2, 3, 5, 6, 4, 2, 2, 1, 6, 5, 4, 6, 5, 2, 2, 5, 4, 5, 6, 3, 4, 1, 3, 5, 3, 0]);

function Solve(x: Int32Array): number {
    let acc: number = 0;
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        let value: number = x[i];
        let divisor: number = 1;
        for (let j: number = 0; (j < 4); (j = ((j + 1) | 0))) {
            if ((j !== i)) {
                (value = (((Math.imul(value, (((x[4] - j) | 0))) | 0) % 7) | 0));
                (divisor = (((Math.imul(divisor, (((i - j) | 0))) | 0) % 7) | 0));
            }
        }
        let inverse: number = 1;
        for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
            (inverse = (((Math.imul(inverse, divisor) | 0) % 7) | 0));
        }
        (acc = (((((acc + (Math.imul(value, inverse) | 0)) | 0)) % 7) | 0));
    }
    return (((((acc + 7) | 0)) % 7) | 0);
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
