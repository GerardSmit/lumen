const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63]);

const Expected: Int32Array = new Int32Array([0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 0, 1, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 0, 1, 0, 1, ((-1) | 0), 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 1, 0, 1, 1, 1, 0, 0, 0, 1, 0, 1, 1]);

function Solve(x: Int32Array): number {
    let faces: Int32Array = new Int32Array(18);
    (faces[0] = 0);
    (faces[1] = 1);
    (faces[2] = 2);
    (faces[3] = 0);
    (faces[4] = 2);
    (faces[5] = 3);
    (faces[6] = 0);
    (faces[7] = 3);
    (faces[8] = 4);
    (faces[9] = 1);
    (faces[10] = 3);
    (faces[11] = 4);
    (faces[12] = 2);
    (faces[13] = 3);
    (faces[14] = 4);
    (faces[15] = 0);
    (faces[16] = 1);
    (faces[17] = 4);
    let v: number = 0;
    let result: number = 0;
    let edges: Int32Array = new Int32Array(5);
    for (let i: number = 0; (i < 5); (i = ((i + 1) | 0))) {
        (edges[i] = 0);
    }
    for (let k: number = 0; (k < 6); (k = ((k + 1) | 0))) {
        if (((((x[0] & (((1 << k) | 0))) | 0)) === 0)) {
            continue;
        }
        let a: number = faces[(Math.imul(3, k) | 0)];
        let b: number = faces[(((Math.imul(3, k) | 0) + 1) | 0)];
        let c: number = faces[(((Math.imul(3, k) | 0) + 2) | 0)];
        (v = ((v | (((((((1 << a) | 0)) | (((1 << b) | 0))) | 0) | (((1 << c) | 0))) | 0)) | 0));
        (edges[a] = ((edges[a] | (((((1 << b) | 0)) | (((1 << c) | 0))) | 0)) | 0));
        (edges[b] = ((edges[b] | ((1 << c) | 0)) | 0));
        (result = ((result + 1) | 0));
    }
    for (let k: number = 0; (k < 5); (k = ((k + 1) | 0))) {
        (result = ((result + (((((v >> k) | 0)) & 1) | 0)) | 0));
        for (let m: number = edges[k]; (m !== 0); (m = ((m & ((m - 1) | 0)) | 0))) {
            (result = ((result - 1) | 0));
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
