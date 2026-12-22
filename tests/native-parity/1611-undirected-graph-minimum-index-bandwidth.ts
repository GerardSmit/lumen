const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 1023, 31, 254, 364, 845, 169, 583, 612, 179, 877, 482, 132, 977, 930, 85, 841, 291, 73, 598, 289, 76, 888, 290, 943, 774, 135, 569, 232, 324, 1011, 711, 866, 844, 357, 6, 691, 481, 11, 126, 433, 984, 35, 985, 52, 750, 118, 919, 640, 631, 348, 337, 477, 949, 150, 554, 175, 26, 429, 997, 445, 659, 37, 730, 993]);

const Expected: Int32Array = new Int32Array([0, 1, 4, 2, 3, 2, 2, 1, 2, 2, 2, 3, 2, 1, 2, 2, 2, 2, 1, 2, 2, 1, 1, 2, 1, 3, 2, 2, 2, 1, 1, 3, 2, 2, 2, 2, 1, 2, 2, 2, 3, 2, 2, 1, 2, 1, 2, 2, 2, 1, 2, 2, 2, 3, 2, 2, 1, 2, 1, 2, 2, 3, 2, 2, 3, 2]);

function Fit(graph: Int32Array, work: Int32Array, bound: number, index: number, used: number): number {
    if ((index === 5)) {
        return 1;
    }
    for (let v: number = 0; (v < 5); (v = ((v + 1) | 0))) {
        if (((((used & (((1 << v) | 0))) | 0)) !== 0)) {
            continue;
        }
        let good: number = 1;
        for (let j: number = 0; (j < ((index - bound) | 0)); (j = ((j + 1) | 0))) {
            if (((((graph[v] & (((1 << work[j]) | 0))) | 0)) !== 0)) {
                (good = 0);
                break;
            }
        }
        if ((good === 0)) {
            continue;
        }
        (work[index] = v);
        if ((Fit(graph, work, bound, ((index + 1) | 0), ((used | (((1 << v) | 0))) | 0)) !== 0)) {
            return 1;
        }
    }
    return 0;
}

function Solve(x: Int32Array): number {
    let graph: Int32Array = new Int32Array(5);
    let bit: number = 0;
    for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
        (graph[u] = 0);
    }
    for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
        for (let v: number = ((u + 1) | 0); (v < 5); (v = ((v + 1) | 0)), (bit = ((bit + 1) | 0))) {
            if (((((x[0] & (((1 << bit) | 0))) | 0)) !== 0)) {
                (graph[u] = ((graph[u] | ((1 << v) | 0)) | 0));
                (graph[v] = ((graph[v] | ((1 << u) | 0)) | 0));
            }
        }
    }
    let work: Int32Array = new Int32Array(5);
    for (let bound: number = 0; (bound < 4); (bound = ((bound + 1) | 0))) {
        if ((Fit(graph, work, bound, 0, 0) !== 0)) {
            return bound;
        }
    }
    return 4;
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
