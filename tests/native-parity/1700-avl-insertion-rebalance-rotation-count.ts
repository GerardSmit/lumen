const Width: number = 8;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 7, 6, 5, 4, 3, 2, 1, 0, 0, 3, 2, 0, 3, 2, 0, 3, 0, 5, 2, 8, 7, 4, 2, 6, 4, 7, 8, 7, 0, 7, 1, 5, 2, 5, 5, 2, 2, 1, 8, 1, 5, 6, 8, 6, 0, 2, 1, 4, 2, 1, 3, 7, 6, 7, 8, 5, 5, 8, 4, 5, 4, 1, 6, 7, 3, 3, 1, 7, 4, 0, 0, 4, 2, 4, 3, 4, 1, 5, 6, 1, 3, 6, 3, 8, 0, 8, 1, 7, 3, 5, 3, 0, 1, 0, 1, 8, 5, 2, 5, 3, 3, 2, 8, 7, 8, 4, 7, 0, 8, 0, 5, 7, 8, 2, 4, 0, 8, 2, 7, 5, 8, 3, 3, 4, 5, 4, 7, 3, 7, 4, 3, 4, 4, 8, 1, 5, 2, 8, 1, 2, 4, 8, 8, 5, 1, 4, 8, 1, 3, 4, 5, 7, 5, 0, 4, 4, 2, 8, 4, 5, 7, 0, 6, 6, 5, 4, 4, 5, 0, 3, 3, 5, 4, 0, 6, 6, 0, 4, 3, 7, 8, 3, 2, 1, 1, 3, 8, 8, 2, 0, 3, 0, 8, 1, 3, 5, 3, 6, 6, 2, 2, 7, 0, 7, 8, 1, 7, 5, 0, 6, 4, 1, 3, 0, 2, 4, 5, 2, 3, 0, 3, 1, 3, 6, 2, 2, 2, 2, 2, 8, 1, 4, 6, 5, 2, 4, 4, 0, 7, 8, 0, 6, 8, 6, 8, 1, 7, 5, 0, 6, 7, 4, 7, 3, 7, 2, 4, 5, 2, 6, 3, 7, 8, 0, 6, 3, 7, 0, 5, 3, 4, 4, 4, 4, 5, 8, 6, 3, 0, 0, 4, 2, 5, 3, 3, 6, 4, 5, 1, 6, 4, 8, 7, 8, 2, 1, 7, 3, 8, 5, 3, 1, 6, 6, 7, 0, 7, 0, 2, 7, 2, 3, 7, 1, 4, 3, 7, 8, 1, 3, 6, 2, 6, 8, 5, 3, 8, 7, 3, 5, 5, 0, 6, 5, 8, 8, 7, 3, 5, 1, 8, 8, 6, 5, 1, 6, 8, 2, 2, 8, 5, 1, 0, 2, 5, 0, 0, 1, 6, 7, 0, 3, 5, 0, 3, 4, 8, 5, 1, 1, 1, 6, 0, 6, 7, 4, 3, 3, 7, 5, 6, 3, 3, 6, 7, 3, 4, 1, 5, 1, 7, 2, 4, 5, 7, 3, 7, 0, 0, 6, 6, 3, 3, 1, 7, 8, 3, 8, 3, 3, 3, 1, 2, 5, 5, 8, 4, 1, 5, 6, 4, 8, 1, 8, 7, 0, 6, 3, 3, 8, 7, 4, 5, 1, 6, 7, 2, 6, 6, 4, 8, 4, 7, 6, 4, 5, 4, 6, 4, 4, 3, 3, 1, 5, 0, 4, 0, 8, 2, 6, 8, 5, 6, 6, 8, 6, 2, 2, 2, 1, 4, 8, 1, 1, 3, 4, 4, 0, 2, 2, 0, 5, 2, 7, 3, 1, 3, 1, 0, 0, 5, 0, 6, 7, 0, 7, 1, 0, 1, 7, 3, 8, 7, 2, 5, 5, 6, 5, 0, 3, 1, 6]);

const Expected: Int32Array = new Int32Array([32, 3204, 4228, 2114, 5222, 4197, 2144, 2180, 6275, 5218, 3168, 3171, 6243, 3168, 3172, 7266, 4195, 4196, 4193, 2146, 4195, 4194, 6244, 3169, 3173, 3169, 3172, 2144, 3173, 3172, 2144, 5218, 6242, 3172, 4225, 5218, 5218, 4192, 4196, 5218, 2146, 4194, 6242, 3169, 5218, 6242, 2146, 3169, 1120, 5218, 4196, 5218, 3170, 2147, 4193, 6243, 5217, 7268, 3169, 2147, 6241, 3169, 2146, 5217, 3170, 5218]);

function Height(work: Int32Array, i: number): number {
    return ((i === 0) ? 0 : work[((((20 + i) | 0) - 1) | 0)]);
}

function Rotate(work: Int32Array, i: number, side: number): number {
    let j: number = work[(((Math.imul(2, i) | 0) + side) | 0)];
    (work[(((Math.imul(2, i) | 0) + side) | 0)] = work[(((Math.imul(2, j) | 0) + (((1 - side) | 0))) | 0)]);
    (work[(((Math.imul(2, j) | 0) + (((1 - side) | 0))) | 0)] = i);
    (work[((((20 + i) | 0) - 1) | 0)] = ((1 + (Math.max(Height(work, work[(Math.imul(2, i) | 0)]), Height(work, work[(((Math.imul(2, i) | 0) + 1) | 0)])) | 0)) | 0));
    (work[((((20 + j) | 0) - 1) | 0)] = ((1 + (Math.max(Height(work, work[(Math.imul(2, j) | 0)]), Height(work, work[(((Math.imul(2, j) | 0) + 1) | 0)])) | 0)) | 0));
    (work[28] = ((work[28] + 1) | 0));
    return j;
}

function Insert(work: Int32Array, root: number, key: number, serial: number): number {
    if ((root === 0)) {
        (work[((((20 + serial) | 0) - 1) | 0)] = 1);
        (work[((28 + serial) | 0)] = key);
        return serial;
    }
    let old: number = work[((28 + root) | 0)];
    if ((old === key)) {
        return root;
    }
    let side: number = ((key > old) ? 1 : 0);
    let i: number = (((Math.imul(2, root) | 0) + side) | 0);
    (work[i] = Insert(work, work[i], key, serial));
    let h: number = Height(work, work[i]);
    let k: number = Height(work, work[(((Math.imul(2, root) | 0) + (((1 - side) | 0))) | 0)]);
    (work[((((20 + root) | 0) - 1) | 0)] = ((1 + (Math.max(h, k) | 0)) | 0));
    if ((h > ((k + 1) | 0))) {
        if (((((key > work[((28 + work[i]) | 0)]) ? 1 : 0)) !== side)) {
            (work[i] = Rotate(work, work[i], ((1 - side) | 0)));
        }
        return Rotate(work, root, side);
    }
    return root;
}

function Solve(x: Int32Array): number {
    let work: Int32Array = new Int32Array(37);
    for (let i: number = 0; (i < 37); (i = ((i + 1) | 0))) {
        (work[i] = 0);
    }
    let root: number = 0;
    for (let i: number = 0; (i < 8); (i = ((i + 1) | 0))) {
        (root = Insert(work, root, x[i], ((i + 1) | 0)));
    }
    return (((((Math.imul(work[((28 + root) | 0)], 1024) | 0) + (Math.imul(32, work[((((20 + root) | 0) - 1) | 0)]) | 0)) | 0) + work[28]) | 0);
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
