const Width: number = 5;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 6, 4, 0, 0, 0, 31, 31, 31, 31, 31, 4, 10, 6, 17, 13, 17, 31, 4, 31, 10, 28, 19, 22, 26, 14, 11, 10, 9, 7, 4, 15, 2, 26, 0, 15, 10, 7, 27, 4, 6, 31, 12, 11, 16, 6, 11, 11, 6, 6, 12, 3, 1, 19, 9, 16, 10, 17, 17, 2, 31, 19, 18, 11, 27, 16, 18, 4, 16, 28, 25, 20, 18, 30, 19, 14, 7, 27, 16, 8, 29, 9, 17, 26, 26, 3, 16, 7, 30, 26, 13, 29, 24, 4, 27, 8, 24, 12, 23, 24, 24, 18, 16, 0, 27, 7, 26, 0, 3, 27, 7, 20, 4, 15, 16, 10, 12, 24, 22, 9, 21, 17, 12, 16, 24, 6, 14, 22, 7, 17, 24, 28, 8, 30, 30, 1, 4, 24, 13, 23, 11, 2, 18, 20, 25, 23, 31, 6, 22, 0, 9, 17, 28, 22, 4, 11, 0, 19, 19, 31, 22, 28, 31, 23, 9, 2, 27, 15, 22, 28, 24, 13, 26, 6, 23, 26, 25, 12, 25, 19, 12, 29, 8, 29, 16, 12, 3, 6, 14, 11, 20, 2, 26, 28, 8, 7, 2, 10, 19, 27, 6, 11, 7, 3, 26, 22, 15, 10, 24, 28, 21, 4, 16, 21, 17, 23, 5, 22, 5, 31, 25, 9, 4, 28, 26, 11, 28, 19, 11, 27, 1, 2, 23, 24, 0, 13, 11, 5, 21, 3, 20, 26, 7, 17, 6, 29, 31, 0, 26, 30, 28, 2, 19, 21, 17, 0, 22, 25, 15, 18, 17, 22, 28, 24, 15, 18, 30, 18, 31, 25, 13, 7, 12, 13, 7, 25, 30, 9, 6, 13, 14, 5, 24, 23, 7, 25, 15, 3, 13, 5, 27, 18, 7, 11, 11, 0, 10, 12, 17, 31, 15, 12, 20, 16, 19, 24, 16, 30, 20, 0, 15, 13, 28, 2, 24, 3]);

const Expected: Int32Array = new Int32Array([0, 0, 1, 3, 1, 2, 2, 1, 2, 1, 3, 1, 1, 2, 2, 1, 2, 1, 2, 1, 1, 1, 2, 2, 0, 1, 1, 1, 2, 1, 1, 1, 2, 2, 2, 1, 1, 2, 2, 1, 1, 1, 1, 2, 1, 1, 2, 2, 1, 1, 2, 2, 0, 1, 2, 2, 2, 3, 2, 1, 2, 3, 1, 1, 1]);

function Solve(x: Int32Array): number {
    let graph: Int32Array = new Int32Array(5);
    for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
        (graph[u] = ((x[u] & ((~(((1 << u) | 0))) | 0)) | 0));
        for (let v: number = 0; (v < 5); (v = ((v + 1) | 0))) {
            if (((v !== u) && ((((x[v] & (((1 << u) | 0))) | 0)) !== 0))) {
                (graph[u] = ((graph[u] | ((1 << v) | 0)) | 0));
            }
        }
    }
    let best: number = 5;
    for (let keep: number = 0; (keep < 32); (keep = ((keep + 1) | 0))) {
        let removed: number = 5;
        let mask: number = keep;
        for (let m: number = keep; (m !== 0); (m = ((m & ((m - 1) | 0)) | 0))) {
            (removed = ((removed - 1) | 0));
        }
        if ((removed >= best)) {
            continue;
        }
        let side: number = 0;
        while ((mask !== 0)) {
            let next: number = ((mask & ((-mask) | 0)) | 0);
            let classBit: number = 0;
            while ((next !== 0)) {
                if ((classBit === 0)) {
                    (side = ((side | next) | 0));
                }
                (mask = ((mask & ((~next) | 0)) | 0));
                let neighbors: number = 0;
                for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
                    if (((((next & (((1 << u) | 0))) | 0)) !== 0)) {
                        (neighbors = ((neighbors | graph[u]) | 0));
                    }
                }
                if (((((neighbors & (((classBit === 0) ? side : ((keep & ((~(((side | mask) | 0))) | 0)) | 0)))) | 0)) !== 0)) {
                    break;
                }
                (next = ((neighbors & mask) | 0));
                (classBit = ((classBit ^ 1) | 0));
            }
            if ((next !== 0)) {
                (removed = 5);
                break;
            }
        }
        (best = (Math.min(best, removed) | 0));
    }
    return best;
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
