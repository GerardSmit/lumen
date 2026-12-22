const Width: number = 8;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 1, 1, 1, 1, 0, 2, 0, 3, 10, 1, 9, 1, 4, 8, 9, 1, 10, 3, 3, 9, 4, 2, 5, 2, 7, 7, 7, 1, 3, 8, 6, 8, 8, 4, 10, 11, 9, 7, 4, 8, 5, 9, 10, 10, 5, 7, 6, 0, 4, 3, 3, 4, 3, 1, 2, 0, 4, 4, 11, 11, 4, 9, 1, 2, 5, 11, 2, 5, 2, 4, 0, 0, 9, 3, 6, 1, 9, 7, 1, 0, 10, 3, 6, 9, 4, 3, 6, 4, 8, 10, 7, 4, 8, 2, 9, 4, 1, 1, 11, 2, 4, 4, 5, 7, 9, 3, 5, 8, 5, 5, 0, 4, 4, 6, 2, 4, 8, 5, 6, 2, 5, 9, 4, 8, 4, 6, 5, 6, 2, 8, 2, 4, 0, 7, 8, 8, 5, 8, 9, 8, 7, 5, 5, 8, 4, 6, 2, 11, 2, 3, 8, 1, 8, 6, 1, 4, 9, 9, 7, 3, 4, 2, 4, 5, 0, 5, 2, 9, 2, 10, 1, 8, 3, 5, 3, 6, 6, 6, 10, 3, 4, 6, 2, 9, 10, 10, 8, 7, 1, 1, 5, 2, 1, 2, 8, 2, 9, 6, 6, 3, 7, 9, 1, 2, 5, 5, 5, 6, 2, 4, 5, 1, 8, 1, 4, 4, 7, 1, 6, 4, 3, 2, 3, 9, 7, 5, 7, 6, 1, 9, 4, 4, 9, 7, 11, 11, 5, 9, 8, 1, 7, 5, 2, 2, 9, 0, 5, 1, 11, 8, 1, 6, 5, 8, 0, 6, 4, 2, 6, 1, 7, 7, 4, 9, 3, 11, 4, 9, 6, 6, 4, 7, 7, 3, 5, 11, 6, 7, 9, 7, 11, 4, 5, 6, 3, 8, 1, 3, 1, 11, 6, 5, 8, 6, 1, 3, 8, 5, 9, 9, 7, 3, 3, 8, 6, 9, 7, 2, 9, 4, 1, 8, 4, 4, 1, 4, 1, 2, 3, 1, 3, 7, 5, 7, 9, 7, 8, 2, 7, 11, 1, 7, 6, 7, 7, 1, 6, 7, 1, 1, 5, 1, 0, 8, 6, 11, 8, 6, 1, 5, 5, 9, 5, 1, 1, 8, 8, 1, 9, 8, 1, 9, 1, 4, 6, 2, 4, 4, 6, 8, 9, 11, 2, 3, 0, 6, 4, 9, 2, 4, 6, 4, 8, 3, 5, 6, 4, 4, 4, 1, 1, 1, 8, 7, 11, 4, 2, 9, 6, 5, 2, 5, 5, 4, 6, 1, 1, 3, 5, 1, 5, 8, 1, 1, 0, 4, 9, 2, 1, 10, 5, 9, 3, 0, 10, 4, 4, 7, 8, 0, 7, 9, 5, 1, 4, 11, 5, 2, 1, 6, 4, 5, 5, 5, 1, 2, 9, 2, 6, 9, 5, 1, 4, 3, 4, 6, 6, 5, 11, 10, 1, 5, 8, 6, 7, 5, 10, 11, 2, 4, 8, 8, 11, 9, 7, 6, 0, 9, 0, 7, 7, 1, 3, 9, 4, 4, 6, 0, 8, 11, 5, 4, 2, 1, 0, 0, 4, 9, 8, 4]);

const Expected: Int32Array = new Int32Array([30, 76, 140, 121, 260, 279, 94, 185, 102, 67, 141, 164, 99, 159, 86, 161, 118, 223, 178, 91, 114, 133, 177, 199, 76, 103, 114, 99, 189, 284, 94, 106, 79, 177, 193, 190, 128, 211, 150, 86, 155, 140, 85, 180, 112, 127, 255, 90, 132, 157, 125, 117, 109, 120, 159, 138, 106, 231, 239, 237, 121, 122, 122]);

function Solve(x: Int32Array): number {
    let work: Int32Array = new Int32Array(4);
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        (work[i] = x[((4 + i) | 0)]);
    }
    let finished: number = 0;
    let result: number = 0;
    let t: number = 0;
    while ((finished < 4)) {
        let chosen: number = ((-1) | 0);
        let next: number = 64;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            if ((work[i] === 0)) {
                continue;
            }
            if ((x[i] > t)) {
                (next = (Math.min(next, x[i]) | 0));
            }
            else {
                if (((chosen < 0) || (work[i] < work[chosen]))) {
                    (chosen = i);
                }
            }
        }
        if ((chosen < 0)) {
            (t = next);
            continue;
        }
        let spend: number = (Math.min(work[chosen], ((next - t) | 0)) | 0);
        (t = ((t + spend) | 0));
        (work[chosen] = ((work[chosen] - spend) | 0));
        if ((work[chosen] === 0)) {
            (finished = ((finished + 1) | 0));
            (result = ((result + (Math.imul((((chosen + 1) | 0)), t) | 0)) | 0));
        }
    }
    return result;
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
