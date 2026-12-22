const Width: number = 2;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 1, 0, 1, 1, 2, 0, 2, 1, 3, 0, 3, 2, 3, 3, 4, 0, 4, 1, 5, 0, 5, 2, 5, 3, 6, 0, 6, 2, 6, 3, 7, 0, 7, 4, 7, 7, 8, 0, 8, 1, 9, 0, 9, 2, 9, 3, 10, 0, 10, 2, 10, 3, 11, 0, 11, 4, 11, 7, 12, 0, 12, 2, 12, 3, 13, 0, 13, 4, 13, 7, 14, 0, 14, 4, 14, 7, 15, 0, 15, 8, 15, 15, 16, 0, 16, 1, 17, 0, 17, 2, 17, 3, 18, 0, 18, 2, 18, 3, 19, 0, 19, 4, 19, 7, 20, 0, 20, 2, 20, 3, 21, 0, 21, 4, 21, 7, 22, 0, 22, 4, 22, 7, 23, 0, 23, 8, 23, 15, 24, 0, 24, 2, 24, 3, 25, 0, 25, 4, 25, 7, 26, 0, 26, 4, 26, 7, 27, 0, 27, 8, 27, 15, 28, 0, 28, 4, 28, 7, 29, 0, 29, 8, 29, 15, 30, 0, 30, 8, 30, 15, 31, 0, 31, 16, 31, 31]);

const Expected: Int32Array = new Int32Array([0, 0, 1, 0, 2, 0, 2, 3, 0, 4, 0, 4, 5, 0, 4, 6, 0, 4, 7, 0, 8, 0, 8, 9, 0, 8, 10, 0, 8, 11, 0, 8, 12, 0, 8, 13, 0, 8, 14, 0, 8, 15, 0, 16, 0, 16, 17, 0, 16, 18, 0, 16, 19, 0, 16, 20, 0, 16, 21, 0, 16, 22, 0, 16, 23, 0, 16, 24, 0, 16, 25, 0, 16, 26, 0, 16, 27, 0, 16, 28, 0, 16, 29, 0, 16, 30, 0, 16, 31]);

function Solve(x: Int32Array): number {
    let bits: number = x[0];
    let rank: number = x[1];
    let result: number = 0;
    while ((bits !== 0)) {
        let low: number = ((bits & ((-bits) | 0)) | 0);
        if (((((rank & 1) | 0)) !== 0)) {
            (result = ((result | low) | 0));
        }
        (rank = ((rank >> 1) | 0));
        (bits = ((bits ^ low) | 0));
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
