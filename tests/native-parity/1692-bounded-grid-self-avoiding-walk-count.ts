const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 1, 0, 16, 0, 2, 0, 4368, 1, 0, 1, 1, 1, 16, 1, 2, 1, 4368, 2, 0, 2, 1, 2, 16, 2, 2, 2, 4368, 3, 0, 3, 1, 3, 16, 3, 2, 3, 4368, 4, 0, 4, 1, 4, 16, 4, 2, 4, 4368, 5, 0, 5, 1, 5, 16, 5, 2, 5, 4368, 6, 0, 6, 1, 6, 16, 6, 2, 6, 4368, 7, 0, 7, 1, 7, 16, 7, 2, 7, 4368, 0, 57360, 6, 4308, 0, 54789, 4, 40780, 1, 56510, 2, 3283, 0, 29230, 1, 14016, 6, 63779, 8, 22117, 7, 40934, 8, 63617, 6, 24329, 7, 59222, 3, 41988, 4, 19965, 7, 37779, 0, 9748, 6, 39049, 7, 36501, 5, 5253, 7, 11633, 6, 41982, 3, 667, 4, 29398, 8, 16455, 2, 39316, 7, 2015, 8, 3423, 6, 7317, 6, 18096, 8, 49128, 0, 7464, 8, 4766]);

const Expected: Int32Array = new Int32Array([1, 0, 1, 1, 1, 2, 0, 1, 1, 1, 4, 0, 2, 2, 2, 10, 0, 4, 4, 4, 22, 0, 10, 10, 9, 48, 0, 20, 20, 18, 80, 0, 36, 36, 31, 126, 0, 48, 48, 38, 1, 5, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 0, 0, 8, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0]);

function Count(cell: number, seen: number, left: number): number {
    if ((left === 0)) {
        return 1;
    }
    let u: number = ((cell % 4) | 0);
    let v: number = ((cell / 4) | 0);
    let result: number = 0;
    if (((u > 0) && ((((seen & (((1 << (((cell - 1) | 0))) | 0))) | 0)) === 0))) {
        (result = ((result + Count(((cell - 1) | 0), ((seen | (((1 << (((cell - 1) | 0))) | 0))) | 0), ((left - 1) | 0))) | 0));
    }
    if (((u < 3) && ((((seen & (((1 << (((cell + 1) | 0))) | 0))) | 0)) === 0))) {
        (result = ((result + Count(((cell + 1) | 0), ((seen | (((1 << (((cell + 1) | 0))) | 0))) | 0), ((left - 1) | 0))) | 0));
    }
    if (((v > 0) && ((((seen & (((1 << (((cell - 4) | 0))) | 0))) | 0)) === 0))) {
        (result = ((result + Count(((cell - 4) | 0), ((seen | (((1 << (((cell - 4) | 0))) | 0))) | 0), ((left - 1) | 0))) | 0));
    }
    if (((v < 3) && ((((seen & (((1 << (((cell + 4) | 0))) | 0))) | 0)) === 0))) {
        (result = ((result + Count(((cell + 4) | 0), ((seen | (((1 << (((cell + 4) | 0))) | 0))) | 0), ((left - 1) | 0))) | 0));
    }
    return result;
}

function Solve(x: Int32Array): number {
    if (((((x[1] & 1) | 0)) !== 0)) {
        return 0;
    }
    return Count(0, ((1 | x[1]) | 0), x[0]);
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
