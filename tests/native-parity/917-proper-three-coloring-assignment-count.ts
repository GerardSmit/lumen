const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1023, 43, 93, 824, 312, 296, 655, 1003, 600, 592, 30, 11, 707, 44, 642, 778, 421, 481, 572, 595, 119, 352, 347, 348, 408, 120, 880, 413, 819, 511, 28, 382, 954, 779, 64, 463, 284, 984, 701, 921, 518, 759, 479, 1019, 619, 947, 245, 152, 722, 498, 193, 333, 668, 738, 202, 29, 536, 108, 40, 718, 550]);

const Expected: Int32Array = new Int32Array([243, 0, 48, 24, 36, 48, 72, 12, 6, 48, 72, 48, 72, 30, 72, 72, 36, 24, 36, 24, 24, 12, 72, 0, 24, 48, 48, 18, 30, 18, 0, 72, 12, 6, 24, 162, 6, 48, 12, 6, 18, 72, 0, 0, 0, 12, 6, 12, 72, 36, 12, 72, 24, 24, 24, 48, 48, 72, 54, 108, 12, 48]);

function Paint(graph: Int32Array, u: number, a: number, b: number, c: number): number {
    if ((u === 5)) {
        return 1;
    }
    let count: number = 0;
    let mask: number = graph[u];
    if (((((a & (((1 << u) | 0))) | 0)) === 0)) {
        (count = ((count + Paint(graph, ((u + 1) | 0), ((a | mask) | 0), b, c)) | 0));
    }
    if (((((b & (((1 << u) | 0))) | 0)) === 0)) {
        (count = ((count + Paint(graph, ((u + 1) | 0), a, ((b | mask) | 0), c)) | 0));
    }
    if (((((c & (((1 << u) | 0))) | 0)) === 0)) {
        (count = ((count + Paint(graph, ((u + 1) | 0), a, b, ((c | mask) | 0))) | 0));
    }
    return count;
}

function Solve(x: Int32Array): number {
    let graph: Int32Array = new Int32Array(5);
    let bit: number = 0;
    for (let u: number = 0; (u < 5); (u = ((u + 1) | 0))) {
        (graph[u] = 0);
        for (let v: number = ((u + 1) | 0); (v < 5); (v = ((v + 1) | 0)), (bit = ((bit + 1) | 0))) {
            if (((((x[0] & (((1 << bit) | 0))) | 0)) !== 0)) {
                (graph[u] = ((graph[u] | ((1 << v) | 0)) | 0));
            }
        }
    }
    return Paint(graph, 0, 0, 0, 0);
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
