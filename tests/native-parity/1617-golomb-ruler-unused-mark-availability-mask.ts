const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 4, 10, 14, 0, 1, 4, 9, 10, 1, 1, 2, 4, 12, 0, 1, 2, 3, 14, 13, 4, 3, 13, 12, 12, 5, 12, 11, 9, 5, 11, 2, 11, 6, 2, 14, 12, 4, 6, 10, 0, 2, 14, 6, 11, 8, 3, 3, 15, 5, 1, 5, 2, 5, 14, 12, 13, 11, 4, 2, 12, 12, 4, 9, 6, 11, 10, 0, 9, 2, 13, 14, 7, 13, 7, 5, 12, 9, 9, 8, 0, 0, 8, 6, 0, 8, 12, 0, 7, 8, 8, 4, 12, 13, 10, 9, 11, 2, 9, 3, 1, 11, 5, 4, 4, 1, 10, 11, 5, 10, 6, 14, 0, 13, 14, 2, 4, 14, 6, 10, 7, 0, 1, 4, 1, 7, 4, 6, 13, 13, 9, 6, 7, 9, 9, 9, 8, 0, 10, 3, 9, 10, 6, 6, 13, 3, 4, 12, 6, 3, 7, 6, 12, 9, 5, 8, 0, 9, 10, 12, 3, 8, 11, 14, 1, 11, 9, 0, 15, 11, 1, 1, 0, 9, 3, 2, 14, 12, 5, 2, 12, 9, 8, 6, 9, 3, 9, 12, 6, 8, 4, 9, 3, 9, 10, 2, 9, 6, 6, 13, 12, 12, 6, 12, 3, 10, 1, 6, 11, 3, 4, 0, 12, 12, 11, 13, 13, 8, 12, 12, 4, 2, 14, 11, 12, 10, 4, 12, 14, 0, 5, 10, 8, 12, 8, 7, 7, 12, 8, 2, 8, 13, 11, 7, 9, 12, 0, 12, 13, 9, 13, 8, 8, 15, 3, 12, 8, 14, 13, 10, 0, 4, 1, 4, 3, 6, 4, 8, 7, 8, 14, 6, 13, 15, 5, 1, 14, 5, 6, 13, 12, 11, 0, 15, 7, 3, 3, 12, 5, 2, 4, 4, 5, 9, 0, 12, 13, 11, 9, 1, 13, 12, 2, 4, 0, 12, 11, 14, 7, 3, 5, 5, 8, 12, 3, 3, 6, 11, 9, 1, 6, 4, 1, 14]);

const Expected: Int32Array = new Int32Array([4096, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 2096, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 49168, 0, 0, 1, 0, 0, 0, 0, 0, 1024, 0, 0, 0, 0, 0, 2, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 0, 0, 0]);

function Solve(x: Int32Array): number {
    let used: number = 0;
    for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
        for (let j: number = ((i + 1) | 0); (j < 4); (j = ((j + 1) | 0))) {
            let shift: number = (Math.abs(((x[i] - x[j]) | 0)) | 0);
            let bit: number = ((1 << shift) | 0);
            if (((shift === 0) || ((((used & bit) | 0)) !== 0))) {
                return 0;
            }
            (used = ((used | bit) | 0));
        }
    }
    let allowed: number = 0;
    for (let v: number = 0; (v <= x[4]); (v = ((v + 1) | 0))) {
        let mask: number = used;
        let okay: number = 1;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            let shift: number = (Math.abs(((x[i] - v) | 0)) | 0);
            let bit: number = ((1 << shift) | 0);
            if (((shift === 0) || ((((mask & bit) | 0)) !== 0))) {
                (okay = 0);
                break;
            }
            (mask = ((mask | bit) | 0));
        }
        if ((okay !== 0)) {
            (allowed = ((allowed | ((1 << v) | 0)) | 0));
        }
    }
    return allowed;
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
