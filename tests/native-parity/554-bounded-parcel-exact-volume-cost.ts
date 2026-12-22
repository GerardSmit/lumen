const Width: number = 9;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([1, 2, 3, 4, 9, 2, 5, 4, 0, 1, 2, 3, 4, 9, 2, 5, 4, 1, 1, 2, 3, 4, 9, 2, 5, 4, 2, 1, 2, 3, 4, 9, 2, 5, 4, 3, 1, 2, 3, 4, 9, 2, 5, 4, 4, 1, 2, 3, 4, 9, 2, 5, 4, 5, 1, 2, 3, 4, 9, 2, 5, 4, 6, 1, 2, 3, 4, 9, 2, 5, 4, 7, 1, 2, 3, 4, 9, 2, 5, 4, 8, 1, 2, 3, 4, 9, 2, 5, 4, 9, 1, 2, 3, 4, 9, 2, 5, 4, 10, 1, 2, 3, 4, 9, 2, 5, 4, 11, 1, 2, 3, 4, 9, 2, 5, 4, 12, 1, 2, 3, 4, 9, 2, 5, 4, 13, 1, 2, 3, 4, 9, 2, 5, 4, 14, 1, 2, 3, 4, 9, 2, 5, 4, 15, 3, 5, 6, 5, 1, 3, 1, 3, 1, 4, 6, 5, 3, 7, 8, 6, 1, 15, 2, 6, 2, 2, 7, 7, 6, 4, 6, 3, 4, 1, 4, 8, 2, 2, 2, 7, 4, 5, 3, 4, 4, 1, 8, 3, 7, 2, 3, 2, 4, 3, 3, 3, 5, 7, 4, 4, 4, 4, 7, 3, 5, 5, 7, 3, 6, 4, 5, 1, 2, 8, 1, 11, 2, 3, 2, 1, 8, 6, 7, 5, 2, 2, 1, 6, 2, 8, 9, 2, 7, 7, 3, 3, 1, 3, 3, 3, 4, 7, 6, 3, 2, 1, 3, 8, 1, 9, 9, 0, 6, 3, 6, 2, 5, 3, 1, 4, 5, 2, 2, 6, 3, 9, 1, 1, 9, 3, 2, 5, 1, 3, 8, 4, 5, 4, 3, 1, 6, 1, 5, 2, 7, 2, 4, 13, 4, 1, 4, 4, 2, 8, 3, 5, 11, 4, 4, 1, 5, 6, 8, 6, 6, 10, 4, 5, 4, 2, 8, 1, 6, 5, 10, 6, 3, 6, 4, 9, 9, 4, 3, 7, 1, 5, 1, 5, 8, 8, 4, 6, 7, 6, 3, 5, 4, 4, 3, 6, 5, 10, 6, 5, 3, 5, 9, 9, 7, 2, 9, 3, 6, 6, 2, 5, 7, 3, 4, 15, 1, 2, 6, 6, 4, 5, 5, 1, 14, 1, 6, 5, 1, 2, 3, 6, 1, 6, 5, 6, 4, 5, 1, 9, 2, 9, 1, 6, 4, 2, 3, 9, 3, 5, 7, 8, 5, 5, 3, 3, 5, 2, 6, 9, 10, 2, 3, 5, 6, 4, 2, 9, 1, 1, 1, 4, 3, 5, 7, 6, 8, 8, 9, 1, 3, 3, 5, 8, 4, 2, 8, 10, 5, 6, 1, 4, 8, 5, 8, 4, 15, 2, 6, 5, 1, 5, 9, 8, 6, 14, 2, 6, 5, 5, 2, 6, 1, 4, 8, 1, 5, 4, 3, 7, 3, 5, 1, 8, 4, 4, 6, 5, 8, 8, 1, 3, 12, 6, 1, 6, 1, 6, 7, 7, 2, 14, 5, 4, 1, 3, 4, 6, 7, 2, 13, 3, 1, 2, 6, 2, 5, 4, 6, 2]);

const Expected: Int32Array = new Int32Array([0, 9, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 1000, 1000, 1000, 1000, 17, 7, 10, 11, 8, 1000, 3, 7, 11, 6, 0, 7, 9, 4, 16, 1000, 12, 2, 12, 14, 9, 16, 11, 7, 3, 1000, 6, 4, 1000, 14, 16, 17, 23, 8, 4, 2, 1000, 10, 4]);

function Solve(x: Int32Array): number {
    let cost: Int32Array = new Int32Array(64);
    for (let i: number = 0; (i < 64); (i = ((i + 1) | 0))) {
        (cost[i] = 1000);
    }
    (cost[0] = 0);
    for (let used: number = 0; (used < 3); (used = ((used + 1) | 0))) {
        for (let volume: number = 0; (volume <= x[8]); (volume = ((volume + 1) | 0))) {
            let current: number = cost[(((Math.imul(used, 16) | 0) + volume) | 0)];
            if ((current === 1000)) {
                continue;
            }
            for (let i: number = 0; (i < 4); (i = ((i + 1) | 0))) {
                let next: number = ((volume + x[i]) | 0);
                if ((next <= x[8])) {
                    let slot: number = (((Math.imul((((used + 1) | 0)), 16) | 0) + next) | 0);
                    (cost[slot] = (Math.min(cost[slot], ((current + x[((4 + i) | 0)]) | 0)) | 0));
                }
            }
        }
    }
    return (Math.min((Math.min(cost[x[8]], cost[((16 + x[8]) | 0)]) | 0), (Math.min(cost[((32 + x[8]) | 0)], cost[((48 + x[8]) | 0)]) | 0)) | 0);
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
