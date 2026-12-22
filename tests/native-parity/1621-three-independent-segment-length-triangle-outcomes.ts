const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 2, 3, 4, 5, 7, 8, 0, 3, 1, 4, 2, 3, 6, 5, 4, 9, 0, 4, 1, 5, 6, 8, 3, 4, 3, 5, 0, 6, 7, 8, 3, 0, 9, 7, 8, 6, 7, 8, 2, 0, 7, 7, 5, 9, 8, 6, 9, 0, 4, 3, 3, 6, 5, 5, 7, 7, 9, 3, 4, 4, 3, 3, 1, 6, 1, 5, 7, 4, 4, 6, 2, 6, 7, 2, 4, 7, 8, 6, 9, 2, 0, 9, 2, 2, 9, 3, 8, 2, 8, 8, 4, 0, 0, 3, 7, 2, 9, 5, 8, 8, 9, 1, 6, 7, 2, 0, 1, 1, 8, 7, 7, 1, 7, 8, 0, 3, 4, 8, 5, 8, 3, 3, 9, 7, 4, 8, 9, 1, 7, 5, 6, 4, 1, 1, 2, 9, 0, 2, 1, 6, 5, 2, 2, 6, 5, 2, 4, 8, 5, 7, 9, 1, 8, 7, 7, 6, 7, 7, 5, 1, 8, 9, 8, 6, 0, 4, 6, 0, 0, 7, 1, 2, 3, 5, 3, 1, 1, 2, 3, 5, 7, 1, 0, 4, 6, 4, 6, 3, 9, 5, 8, 7, 2, 5, 9, 3, 3, 1, 3, 2, 8, 5, 4, 7, 1, 6, 6, 0, 9, 9, 2, 8, 7, 5, 6, 4, 3, 2, 0, 2, 4, 9, 9, 6, 2, 4, 3, 7, 9, 2, 4, 4, 2, 0, 3, 2, 2, 2, 7, 2, 9, 0, 5, 4, 9, 8, 9, 2, 7, 6, 1, 7, 5, 0, 7, 2, 2, 4, 2, 5, 8, 6, 1, 2, 7, 2, 4, 5, 8, 3, 8, 8, 1, 7, 9, 0, 0, 2, 6, 5, 2, 7, 9, 3, 4, 9, 3, 5, 8, 8, 4, 5, 3, 6, 9, 9, 6, 4, 9, 9, 7, 0, 5, 5, 7, 7, 4, 7, 0, 8, 4, 6, 3, 8, 9, 9, 6, 6, 7, 8, 2, 2, 6, 6, 7, 1, 3, 2, 7, 7, 5, 6, 3, 6, 4, 4, 3, 8, 6, 4, 7, 9, 6, 0, 2, 1, 3, 5, 6, 4, 6, 6, 3, 6, 2, 7, 4, 1, 0, 6, 8, 9, 8, 7, 1, 5, 6, 6, 0, 8, 7, 1, 2, 4, 7, 8, 2, 8]);

const Expected: Int32Array = new Int32Array([8, 0, 1, 3, 3, 3, 4, 3, 4, 4, 8, 4, 2, 6, 6, 2, 6, 1, 4, 0, 6, 2, 4, 3, 2, 4, 6, 5, 4, 2, 0, 2, 3, 7, 2, 5, 2, 7, 1, 4, 0, 4, 4, 4, 2, 1, 4, 2, 1, 4, 4, 8, 4, 3, 4, 4, 4, 8, 5, 1, 8, 1, 5, 2, 4]);

function Solve(x: Int32Array): number {
    let result: number = 0;
    for (let s: number = 0; (s < 8); (s = ((s + 1) | 0))) {
        let u: number = x[((s & 1) | 0)];
        let v: number = x[((2 + ((((((s >> 1) | 0)) & 1) | 0))) | 0)];
        let w: number = x[((4 + (((s >> 2) | 0))) | 0)];
        if (((w > (Math.abs(((u - v) | 0)) | 0)) && (w < ((u + v) | 0)))) {
            (result = ((result + 1) | 0));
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
