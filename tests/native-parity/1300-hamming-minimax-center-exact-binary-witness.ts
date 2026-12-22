const Width: number = 4;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 127, 0, 127, 21, 12, 43, 33, 24, 50, 85, 83, 125, 123, 80, 38, 13, 48, 63, 48, 30, 117, 100, 102, 53, 95, 84, 5, 115, 93, 46, 38, 4, 49, 52, 105, 6, 96, 3, 125, 98, 47, 42, 12, 15, 79, 110, 30, 40, 101, 4, 90, 3, 42, 67, 80, 99, 65, 3, 30, 70, 60, 45, 111, 75, 16, 66, 36, 34, 43, 12, 39, 45, 111, 17, 126, 107, 72, 99, 6, 26, 14, 119, 30, 57, 58, 30, 21, 50, 115, 70, 38, 53, 55, 90, 89, 35, 74, 29, 75, 95, 112, 16, 20, 98, 11, 81, 30, 88, 74, 41, 20, 4, 4, 100, 21, 29, 3, 44, 101, 88, 26, 17, 58, 62, 127, 45, 33, 13, 69, 13, 13, 59, 50, 70, 40, 23, 25, 12, 60, 126, 22, 105, 69, 33, 21, 105, 5, 86, 7, 21, 106, 50, 37, 112, 58, 16, 125, 60, 114, 104, 28, 69, 91, 69, 79, 109, 28, 3, 53, 44, 17, 112, 48, 61, 36, 115, 30, 40, 105, 3, 26, 54, 119, 74, 5, 32, 60, 64, 103, 2, 80, 127, 123, 91, 123, 52, 46, 16, 63, 11, 34, 88, 39, 7, 104, 30, 119, 68, 9, 9, 112, 32, 122, 120, 47, 2, 27, 56, 105, 48, 115, 10, 13, 44, 98, 103, 106, 19, 85, 18, 77, 73, 84, 112, 94, 79, 108, 81, 39]);

const Expected: Int32Array = new Int32Array([0, 7, 1, 16, 118, 21, 52, 85, 63, 32, 37, 6, 14, 64, 0, 2, 14, 1, 46, 31, 11, 22, 16, 98, 19, 9, 81, 18, 0, 4, 4, 24, 39, 5, 10, 29, 12, 1, 0, 32, 49, 9, 13, 4, 52, 59, 19, 8, 65, 123, 22, 0, 34, 0, 40, 8, 1, 110, 1, 88, 69]);

function Solve(x: Int32Array): number {
    let best: number = 8;
    let index: number = ((-1) | 0);
    for (let w: number = 0; (w < 128); (w = ((w + 1) | 0))) {
        let radius: number = 0;
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            let distance: number = 0;
            for (let j: number = ((w ^ x[i]) | 0); (j !== 0); (j = ((j & ((j - 1) | 0)) | 0))) {
                (distance = ((distance + 1) | 0));
            }
            (radius = (Math.max(radius, distance) | 0));
            if ((radius >= best)) {
                break;
            }
        }
        if ((radius < best)) {
            (best = radius);
            (index = w);
        }
    }
    return index;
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
