const Width: number = 10;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 2, 3, 4, 5, 1, 2, 3, 4, 5, 1, 1, 1, 9, 10, 3, 4, 5, 6, 7, 9, 9, 9, 9, 9, 9, 1, 9, 9, 9, 12, 2, 8, 12, 2, 7, 13, 1, 12, 13, 13, 6, 2, 3, 10, 8, 14, 8, 5, 2, 2, 10, 13, 9, 13, 3, 8, 9, 14, 3, 11, 1, 6, 3, 6, 13, 3, 6, 9, 9, 8, 5, 9, 8, 4, 3, 5, 11, 9, 1, 1, 3, 4, 14, 4, 8, 6, 8, 4, 12, 4, 13, 9, 11, 9, 14, 5, 2, 8, 11, 4, 4, 5, 8, 2, 13, 7, 3, 5, 6, 11, 1, 13, 11, 12, 10, 6, 14, 4, 7, 4, 1, 9, 8, 14, 1, 10, 9, 6, 7, 3, 7, 10, 12, 14, 12, 14, 11, 10, 1, 13, 14, 3, 1, 5, 1, 7, 4, 11, 11, 10, 3, 9, 9, 13, 10, 13, 10, 2, 7, 5, 11, 12, 12, 9, 5, 4, 4, 13, 9, 2, 3, 14, 1, 2, 7, 11, 13, 2, 14, 14, 9, 1, 13, 8, 11, 7, 13, 13, 7, 12, 5, 3, 7, 4, 11, 10, 9, 9, 12, 3, 3, 10, 7, 9, 1, 14, 10, 14, 9, 10, 1, 12, 7, 4, 6, 10, 14, 8, 4, 14, 4, 6, 4, 8, 5, 3, 9, 2, 10, 6, 9, 9, 7, 4, 14, 12, 6, 1, 2, 11, 4, 8, 6, 9, 13, 8, 5, 7, 13, 12, 14, 1, 11, 14, 2, 3, 6, 10, 5, 2, 5, 11, 14, 1, 6, 1, 11, 6, 1, 4, 3, 14, 2, 10, 1, 4, 5, 7, 5, 10, 8, 6, 5, 1, 4, 6, 9, 13, 6, 6, 2, 14, 8, 9, 2, 7, 11, 7, 10, 14, 14, 1, 14, 9, 7, 8, 6, 3, 5, 11, 4, 7, 13, 2, 10, 3, 9, 9, 5, 2, 3, 11, 10, 6, 9, 14, 9, 5, 5, 2, 2, 12, 1, 12, 3, 5, 7, 11, 1, 14, 8, 5, 1, 9, 3, 11, 7, 3, 2, 6, 4, 9, 4, 6, 11, 12, 8, 5, 1, 2, 11, 1, 1, 10, 9, 5, 14, 6, 1, 1, 8, 14, 11, 4, 3, 10, 3, 14, 7, 4, 1, 13, 6, 6, 13, 4, 8, 9, 4, 5, 12, 5, 9, 9, 9, 6, 5, 13, 4, 11, 5, 9, 8, 3, 12, 7, 12, 11, 3, 2, 8, 11, 4, 13, 12, 5, 8, 6, 9, 11, 2, 6, 11, 11, 4, 3, 8, 4, 8, 10, 13, 1, 5, 8, 13, 4, 10, 1, 2, 2, 10, 1, 14, 6, 9, 7, 4, 11, 12, 6, 9, 1, 3, 9, 1, 4, 8, 10, 14, 9, 4, 3, 1, 5, 8, 14, 7, 6, 12, 1, 1, 10, 4, 7, 6, 3, 6, 3, 3, 2, 4, 12, 8, 10, 6, 2, 14, 11, 7, 14, 10, 12, 9, 2, 8, 5, 12, 6, 2, 9, 8, 1, 9, 11, 3, 8, 5, 12, 8]);

const Expected: Int32Array = new Int32Array([0, 18, 64, 1, 4, 56, 0, 22, 4, 21, 0, 45, 17, 4, 13, 5, 71, 0, 2, 0, 4, 0, 22, 26, 0, 193, 35, 75, 0, 10, 165, 13, 1, 26, 42, 9, 1, 3, 0, 10, 0, 5, 71, 25, 4, 0, 0, 18, 1, 52, 11]);

function Solve(x: Int32Array): number {
    let duration: Int32Array = new Int32Array(5);
    let deadline: Int32Array = new Int32Array(5);
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        let d: number = x[i];
        let due: number = x[((5 + i) | 0)];
        let j: number = ((i - 1) | 0);
        while (((j >= 0) && (duration[j] > d))) {
            (duration[((j + 1) | 0)] = duration[j]);
            (j = ((j - 1) | 0));
        }
        (duration[((j + 1) | 0)] = d);
        (j = ((i - 1) | 0));
        while (((j >= 0) && (deadline[j] > due))) {
            (deadline[((j + 1) | 0)] = deadline[j]);
            (j = ((j - 1) | 0));
        }
        (deadline[((j + 1) | 0)] = due);
    }
    let loss: number = 0;
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        let late: number = (Math.max(0, ((duration[i] - deadline[i]) | 0)) | 0);
        (loss = ((loss + (Math.imul(late, late) | 0)) | 0));
    }
    return loss;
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
