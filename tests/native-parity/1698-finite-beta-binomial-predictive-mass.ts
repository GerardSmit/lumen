const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 0, 0, 1, 1, 4, 2, 2, 1, 4, 0, 1, 2, 4, 1, 3, 2, 2, 0, 3, 2, 2, 0, 1, 5, 0, 0, 3, 6, 5, 3, 5, 4, 4, 0, 4, 1, 4, 1, 3, 2, 0, 0, 2, 1, 0, 0, 2, 4, 5, 3, 2, 2, 0, 0, 6, 1, 0, 0, 4, 4, 4, 2, 1, 5, 5, 5, 4, 1, 4, 3, 5, 6, 1, 0, 4, 5, 4, 2, 5, 2, 4, 1, 2, 5, 1, 1, 4, 3, 0, 0, 1, 2, 1, 0, 5, 6, 1, 1, 2, 5, 4, 1, 5, 6, 1, 0, 6, 6, 5, 4, 3, 5, 2, 2, 3, 4, 4, 0, 4, 2, 5, 4, 1, 3, 5, 3, 1, 4, 2, 0, 4, 1, 4, 4, 5, 3, 2, 0, 5, 5, 4, 3, 1, 1, 0, 0, 6, 2, 0, 0, 4, 2, 2, 1, 5, 3, 0, 0, 1, 1, 4, 0, 4, 1, 2, 2, 6, 3, 3, 3, 1, 5, 3, 1, 4, 6, 5, 1, 1, 6, 1, 0, 4, 4, 3, 0, 6, 3, 0, 0, 4, 3, 4, 4, 6, 6, 5, 2, 3, 6, 0, 0, 6, 5, 4, 0, 4, 4, 5, 0, 1, 1, 5, 2, 4, 4, 2, 2, 2, 1, 2, 0, 3, 6, 4, 4, 3, 5, 5, 0, 4, 5, 4, 1, 2, 6, 5, 3, 1, 2, 1, 1, 3, 4, 0, 0, 3, 3, 0, 0, 1, 6, 1, 0, 3, 4, 4, 0, 4, 2, 4, 1]);

const Expected: Int32Array = new Int32Array([1024, 204, 68, 273, 204, 204, 1024, 167, 72, 58, 1024, 1024, 162, 1024, 1024, 310, 4, 292, 558, 310, 97, 292, 1024, 682, 465, 341, 558, 177, 170, 170, 284, 109, 682, 512, 170, 250, 1024, 1024, 390, 1024, 204, 682, 347, 274, 257, 877, 170, 1024, 170, 275, 1024, 71, 72, 170, 284, 170, 31, 162, 289, 108, 341, 1024, 1024, 877, 170, 130]);

function Solve(x: Int32Array): number {
    let u: number = x[0];
    let v: number = x[1];
    let n: number = x[2];
    let k: number = x[3];
    let top: number = 1;
    let bottom: number = 1;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        (bottom = (Math.imul(bottom, ((((u + v) | 0) + i) | 0)) | 0));
    }
    for (let i: number = 0; (i < k); (i = ((i + 1) | 0))) {
        (top = (((Math.imul(top, (((n - i) | 0))) | 0) / (((i + 1) | 0))) | 0));
    }
    for (let i: number = 0; (i < k); (i = ((i + 1) | 0))) {
        (top = (Math.imul(top, ((u + i) | 0)) | 0));
    }
    for (let i: number = 0; (i < ((n - k) | 0)); (i = ((i + 1) | 0))) {
        (top = (Math.imul(top, ((v + i) | 0)) | 0));
    }
    return (((Math.imul(1024, top) | 0) / bottom) | 0);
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
