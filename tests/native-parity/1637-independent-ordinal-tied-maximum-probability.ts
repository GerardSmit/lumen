const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 1, 1, 1, 4, 1, 1, 1, 1, 1, 4, 4, 4, 4, 1, 4, 4, 4, 4, 2, 7, 2, 1, 2, 1, 4, 4, 3, 6, 3, 7, 2, 3, 5, 3, 3, 2, 1, 6, 4, 5, 7, 7, 4, 4, 6, 5, 6, 6, 3, 6, 3, 4, 4, 4, 5, 4, 7, 5, 3, 7, 5, 2, 1, 1, 7, 2, 5, 7, 3, 3, 7, 6, 7, 2, 6, 5, 2, 7, 3, 1, 1, 6, 2, 2, 3, 4, 1, 4, 2, 3, 7, 4, 1, 2, 3, 2, 5, 3, 4, 1, 6, 6, 3, 4, 2, 3, 6, 3, 1, 5, 3, 3, 3, 3, 7, 4, 1, 6, 1, 4, 2, 2, 4, 1, 4, 6, 2, 4, 2, 5, 3, 2, 3, 4, 2, 6, 3, 1, 1, 6, 5, 6, 5, 1, 5, 5, 1, 5, 1, 2, 1, 3, 7, 2, 4, 4, 4, 7, 1, 6, 1, 7, 6, 2, 6, 6, 2, 4, 1, 3, 4, 4, 7, 3, 7, 7, 2, 4, 1, 4, 3, 7, 7, 2, 5, 5, 4, 6, 4, 7, 2, 7, 2, 4, 5, 1, 5, 7, 4, 3, 1, 7, 4, 1, 4, 3, 1, 1, 2, 5, 1, 6, 3, 3, 3, 3, 4, 2, 1, 3, 5, 2, 5, 2, 1, 5, 4, 5, 1, 6, 4, 5, 6, 1, 7, 3, 1, 3, 1, 7, 4, 1, 2, 4, 3, 6, 3, 1, 1, 2, 6, 4, 4, 2, 5, 2, 1, 6, 3, 1, 3, 5, 1, 1, 6, 1, 2, 2, 4, 3, 1, 2, 4, 4, 3, 3, 2, 7, 1, 5, 5, 4, 4, 2, 4, 5, 4, 4, 2, 6, 4, 7, 2, 2, 1, 3, 7, 1, 3, 6, 3, 2, 4, 2, 7, 5, 3, 3, 2, 1, 6, 1, 1, 4, 7, 3, 7, 2, 2, 4, 2, 3, 2, 3]);

const Expected: Int32Array = new Int32Array([256, 0, 144, 84, 210, 13, 7, 7, 1, 10, 2, 10, 215, 5, 45, 6, 21, 64, 36, 5, 2, 194, 22, 210, 176, 48, 5, 206, 184, 184, 30, 192, 45, 200, 11, 210, 40, 1, 2, 1, 210, 42, 5, 163, 51, 189, 190, 207, 4, 199, 48, 4, 204, 10, 10, 203, 64, 67, 39, 0, 42, 39, 42, 36, 21]);

function Solve(x: Int32Array): number {
    let expected: number = 0;
    for (let value: number = 1; (value <= 7); (value = ((value + 1) | 0))) {
        let ways: Int32Array = new Int32Array(5);
        (ways[0] = 1);
        for (let j: number = 1; (j < 5); (j = ((j + 1) | 0))) {
            (ways[j] = 0);
        }
        for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
            let below: number = (Math.min(((value - 1) | 0), x[i]) | 0);
            let can: number = ((value <= x[i]) ? 1 : 0);
            for (let j: number = ((i + 1) | 0); (j > 0); (j = ((j - 1) | 0))) {
                (ways[j] = (((Math.imul(below, ways[j]) | 0) + (Math.imul(can, ways[((j - 1) | 0)]) | 0)) | 0));
            }
            (ways[0] = (Math.imul(ways[0], below) | 0));
        }
        (expected = ((expected + ways[x[4]]) | 0));
    }
    return ((((Math.imul(256, expected) | 0)) / ((Math.imul((Math.imul((Math.imul(x[0], x[1]) | 0), x[2]) | 0), x[3]) | 0))) | 0);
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
