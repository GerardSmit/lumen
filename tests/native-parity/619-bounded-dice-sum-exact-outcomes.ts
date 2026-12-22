const Width: number = 3;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([2, 1, 0, 2, 1, 1, 2, 1, 2, 2, 1, 1, 2, 1, 2, 2, 1, 3, 2, 2, 1, 2, 2, 2, 2, 2, 3, 2, 2, 2, 2, 2, 4, 2, 2, 5, 2, 3, 2, 2, 3, 3, 2, 3, 4, 2, 3, 3, 2, 3, 6, 2, 3, 7, 2, 4, 3, 2, 4, 4, 2, 4, 5, 2, 4, 4, 2, 4, 8, 2, 4, 9, 4, 1, 0, 4, 1, 1, 4, 1, 2, 4, 1, 2, 4, 1, 4, 4, 1, 5, 4, 2, 1, 4, 2, 2, 4, 2, 3, 4, 2, 4, 4, 2, 8, 4, 2, 9, 4, 3, 2, 4, 3, 3, 4, 3, 4, 4, 3, 6, 4, 3, 12, 4, 3, 13, 4, 4, 3, 4, 4, 4, 4, 4, 5, 4, 4, 8, 4, 4, 16, 4, 4, 17, 6, 1, 0, 6, 1, 1, 6, 1, 2, 6, 1, 3, 6, 1, 6, 6, 1, 7, 6, 2, 1, 6, 2, 2, 6, 2, 3, 6, 2, 6, 6, 2, 12, 6, 2, 13, 6, 3, 2, 6, 3, 3, 6, 3, 4, 6, 3, 9, 6, 3, 18, 6, 3, 19, 6, 4, 3, 6, 4, 4, 6, 4, 5, 6, 4, 12, 6, 4, 24, 6, 4, 25]);

const Expected: Int32Array = new Int32Array([0, 1, 1, 1, 1, 0, 0, 1, 2, 1, 1, 0, 0, 1, 3, 1, 1, 0, 0, 1, 4, 1, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 2, 3, 1, 0, 0, 1, 3, 10, 1, 0, 0, 1, 4, 31, 1, 0, 0, 1, 1, 1, 1, 0, 0, 1, 2, 5, 1, 0, 0, 1, 3, 25, 1, 0, 0, 1, 4, 125, 1, 0]);

function Solve(x: Int32Array): number {
    let oldWays: Int32Array = new Int32Array(26);
    let newWays: Int32Array = new Int32Array(26);
    let total: number = x[2];
    let faces: number = x[0];
    for (let j: number = 0; (j <= total); (j = ((j + 1) | 0))) {
        (oldWays[j] = 0);
    }
    (oldWays[0] = 1);
    for (let i: number = 0; (i < x[1]); (i = ((i + 1) | 0))) {
        let running: number = 0;
        for (let s: number = 0; (s <= total); (s = ((s + 1) | 0))) {
            if ((s >= 1)) {
                (running = ((running + oldWays[((s - 1) | 0)]) | 0));
            }
            if ((s > faces)) {
                (running = ((running - oldWays[((((s - faces) | 0) - 1) | 0)]) | 0));
            }
            (newWays[s] = running);
        }
        for (let s: number = 0; (s <= total); (s = ((s + 1) | 0))) {
            (oldWays[s] = newWays[s]);
        }
    }
    return oldWays[total];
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
