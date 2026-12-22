const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 0, 1, 2, 0, 0, 5, 0, 1, 2, 2, 1, 3, 0, 1, 1, 3, 1, 4, 0, 0, 2, 0, 3, 3, 0, 1, 0, 2, 4, 4, 0, 1, 1, 1, 4, 4, 0, 0, 1, 0, 4, 2, 0, 0, 0, 3, 0, 1, 0, 0, 1, 1, 2, 4, 0, 0, 1, 1, 2, 3, 0, 1, 1, 3, 3, 1, 0, 0, 1, 3, 3, 4, 0, 0, 1, 1, 0, 4, 0, 0, 0, 1, 1, 4, 0, 0, 2, 0, 0, 0, 0, 1, 0, 1, 2, 4, 0, 0, 2, 2, 0, 1, 0, 1, 2, 1, 4, 3, 0, 1, 0, 0, 1, 3, 0, 0, 1, 2, 4, 3, 0, 1, 2, 2, 3, 1, 0, 0, 1, 0, 4, 0, 0, 0, 1, 1, 2, 5, 0, 1, 1, 3, 3, 5, 0, 0, 1, 0, 2, 4, 0, 0, 0, 2, 0, 1, 0, 1, 2, 0, 2, 1, 0, 1, 1, 3, 3, 0, 0, 1, 2, 1, 1, 5, 0, 1, 0, 2, 4, 0, 0, 1, 2, 0, 0, 0, 0, 0, 0, 2, 1, 3, 0, 0, 1, 2, 0, 2, 0, 1, 1, 0, 1, 1, 0, 1, 2, 0, 1, 3, 0, 1, 2, 1, 3, 4, 0, 0, 2, 3, 3, 1, 0, 0, 2, 0, 4, 0, 0, 1, 1, 0, 0, 1, 0, 0, 1, 0, 2, 2, 0, 0, 0, 2, 0, 1, 0, 1, 2, 0, 2, 1, 0, 0, 2, 3, 0, 2, 0, 0, 2, 2, 2, 1, 0, 0, 1, 2, 0, 3, 0, 1, 2, 1, 3, 1, 0, 1, 2, 0, 0, 5, 0, 1, 2, 0, 1, 0, 0, 0, 2, 3, 1, 0, 0, 0, 2, 2, 1, 0, 0, 1, 2, 2, 4, 2, 0, 1, 2, 2, 0, 5, 0, 0, 2, 1, 0, 3, 0, 0, 1, 1, 4, 2, 0, 0, 0, 0, 3, 1, 0, 1, 0, 3, 1, 3, 0, 1, 0, 1, 3, 4, 0, 1, 0, 3, 3, 4, 0, 1, 2, 3, 3, 5, 0, 0, 2, 3, 3, 3]);

const Expected: Int32Array = new Int32Array([303, 448, 429, 389, 389, 405, 433, 347, 418, 383, 438, 440, 349, 414, 398, 396, 337, 415, 401, 430, 401, 494, 387, 375, 454, 377, 418, 385, 393, 396, 369, 452, 392, 423, 395, 339, 435, 429, 450, 373, 361, 396, 385, 393, 388, 399, 440, 390, 429, 396, 433, 398, 356, 453, 438, 439, 386, 412, 437, 417, 399, 367]);

function Solve(x: Int32Array): number {
    let size: Int32Array = new Int32Array(7);
    let dist: Int32Array = new Int32Array(7);
    for (let i: number = 0; (i < 7); (i = ((i + 1) | 0))) {
        (size[i] = 1);
        (dist[i] = 0);
    }
    for (let v: number = 6; (v > 0); (v = ((v - 1) | 0))) {
        let p: number = x[((v - 1) | 0)];
        (size[p] = ((size[p] + size[v]) | 0));
        (dist[p] = ((dist[p] + ((dist[v] + size[v]) | 0)) | 0));
    }
    let weighted: number = dist[0];
    for (let v: number = 1; (v < 7); (v = ((v + 1) | 0))) {
        (dist[v] = ((((dist[x[((v - 1) | 0)]] + 7) | 0) - (Math.imul(2, size[v]) | 0)) | 0));
        (weighted = ((weighted + (Math.imul((((v + 1) | 0)), dist[v]) | 0)) | 0));
    }
    return weighted;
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
