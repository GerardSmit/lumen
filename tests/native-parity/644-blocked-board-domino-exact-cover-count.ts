const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 3, 7, 255, 511, 4093, 4094, 4095, 971, 3893, 2073, 1066, 1910, 2769, 1564, 824, 1246, 3194, 557, 949, 957, 2939, 2035, 687, 241, 2217, 151, 3537, 2413, 3013, 2975, 58, 3088, 1356, 3233, 1181, 1821, 4014, 1232, 975, 2235, 204, 2863, 557, 2512, 3046, 1442, 3542, 2341, 457, 2363, 1228, 2841, 1204, 563, 419, 2751, 3147, 1562, 2208, 471, 3019, 2543, 1060, 2385, 345, 3161, 1420, 3632, 1064, 3940, 1605, 3929]);

const Expected: Int32Array = new Int32Array([11, 0, 7, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

function AddRow(used: number, outgoing: number, count: number, next: Int32Array): number {
    if ((used === 15)) {
        (next[outgoing] = ((next[outgoing] + count) | 0));
        return 0;
    }
    let first: number = 1;
    while (((((used & first) | 0)) !== 0)) {
        (first = (Math.imul(first, 2) | 0));
    }
    let second: number = (Math.imul(first, 2) | 0);
    if (((second < 16) && ((((used & second) | 0)) === 0))) {
        AddRow(((((used | first) | 0) | second) | 0), outgoing, count, next);
    }
    AddRow(((used | first) | 0), ((outgoing | first) | 0), count, next);
    return 0;
}

function Solve(x: Int32Array): number {
    let ways: Int32Array = new Int32Array(16);
    let next: Int32Array = new Int32Array(16);
    for (let m: number = 0; (m < 16); (m = ((m + 1) | 0))) {
        (ways[m] = 0);
    }
    (ways[0] = 1);
    for (let row: number = 0; (row < 3); (row = ((row + 1) | 0))) {
        for (let m: number = 0; (m < 16); (m = ((m + 1) | 0))) {
            (next[m] = 0);
        }
        let blocked: number = (((((x[0] >> ((Math.imul(4, row) | 0))) | 0)) & 15) | 0);
        for (let m: number = 0; (m < 16); (m = ((m + 1) | 0))) {
            if ((((((blocked & m) | 0)) === 0) && (ways[m] > 0))) {
                AddRow(((m | blocked) | 0), 0, ways[m], next);
            }
        }
        for (let m: number = 0; (m < 16); (m = ((m + 1) | 0))) {
            (ways[m] = next[m]);
        }
    }
    return ways[0];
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
