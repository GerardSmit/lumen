const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 0, 2, 1, 3, 4, 5, 1, 0, 2, 3, 4, 5, 3, 1, 2, 0, 4, 5, 0, 1, 5, 3, 4, 2, 1, 3, 4, 0, 5, 2, 0, 3, 1, 5, 4, 2, 4, 3, 1, 5, 0, 2, 1, 0, 4, 2, 5, 3, 5, 4, 3, 2, 0, 1, 1, 5, 3, 2, 0, 4, 0, 3, 2, 4, 1, 5, 1, 5, 4, 0, 3, 2, 0, 2, 1, 5, 4, 3, 0, 2, 3, 4, 1, 5, 3, 0, 4, 2, 1, 5, 1, 0, 2, 5, 4, 3, 1, 5, 3, 0, 2, 4, 4, 5, 2, 0, 3, 1, 1, 2, 4, 5, 0, 3, 3, 2, 5, 0, 1, 4, 0, 2, 1, 4, 5, 3, 2, 4, 3, 5, 0, 1, 0, 1, 5, 3, 4, 2, 3, 5, 2, 1, 4, 0, 1, 0, 5, 2, 3, 4, 1, 0, 2, 5, 4, 3, 0, 3, 5, 4, 1, 2, 3, 5, 4, 1, 2, 0, 1, 2, 4, 3, 0, 5, 4, 0, 2, 5, 3, 1, 3, 4, 2, 0, 1, 5, 0, 2, 3, 4, 1, 5, 1, 5, 4, 2, 0, 3, 3, 5, 4, 2, 1, 0, 1, 4, 3, 2, 5, 0, 4, 5, 0, 2, 1, 3, 3, 5, 0, 2, 4, 1, 3, 5, 1, 4, 2, 0, 0, 4, 2, 1, 5, 3, 4, 1, 5, 0, 2, 3, 4, 3, 2, 1, 5, 0, 5, 1, 0, 2, 4, 3, 3, 1, 4, 5, 0, 2, 1, 0, 2, 3, 5, 4, 2, 0, 1, 3, 5, 4, 3, 4, 1, 2, 0, 5, 3, 1, 2, 5, 4, 0, 2, 0, 4, 3, 1, 5, 3, 5, 4, 0, 1, 2, 1, 2, 5, 3, 4, 0, 4, 3, 2, 0, 1, 5, 0, 2, 4, 1, 3, 5, 1, 4, 2, 3, 5, 0, 5, 4, 3, 1, 2, 0, 1, 5, 0, 4, 3, 2, 0, 4, 1, 2, 5, 3, 1, 3, 5, 0, 4, 2, 5, 4, 1, 3, 0, 2, 5, 2, 1, 3, 4, 0, 1, 5, 4, 0, 3, 2, 4, 2, 0, 3, 1, 5]);

const Expected: Int32Array = new Int32Array([0, ((-1) | 0), 1, 1, ((-1) | 0), ((-1) | 0), ((-1) | 0), 8, ((-1) | 0), 14, 16, 4, 7, 20, ((-1) | 0), ((-1) | 0), ((-1) | 0), 15, 17, 14, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 17, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 11, ((-1) | 0), ((-1) | 0), ((-1) | 0), 7, ((-1) | 0), ((-1) | 0), 7, ((-1) | 0), 8, ((-1) | 0), 13, 12, ((-1) | 0), 13, ((-1) | 0), 3, 5, ((-1) | 0), 3, ((-1) | 0), 18, 16, 19, 10, ((-1) | 0), 7, ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let codes: Int32Array = new Int32Array(720);
    let dist: Int32Array = new Int32Array(720);
    let seen: Int32Array = new Int32Array(16384);
    for (let i: number = 0; (i < 16384); (i = ((i + 1) | 0))) {
        (seen[i] = 0);
    }
    let code: number = 0;
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (code = ((code | ((x[i] << ((Math.imul(3, i) | 0))) | 0)) | 0));
    }
    let target: number = 0;
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (target = ((target | ((i << ((Math.imul(3, i) | 0))) | 0)) | 0));
    }
    (codes[0] = code);
    (dist[0] = 0);
    let tail: number = 1;
    (seen[((code >> 4) | 0)] = ((seen[((code >> 4) | 0)] | ((1 << (((code & 15) | 0))) | 0)) | 0));
    for (let head: number = 0; (head < tail); (head = ((head + 1) | 0))) {
        let state: number = codes[head];
        if ((state === target)) {
            return dist[head];
        }
        let pos: number = 0;
        while ((((((((state >> ((Math.imul(3, pos) | 0))) | 0)) & 7) | 0)) !== 0)) {
            (pos = ((pos + 1) | 0));
        }
        for (let j: number = 0; (j < 6); (j = ((j + 1) | 0))) {
            if (((((Math.abs(((((j / 3) | 0) - ((pos / 3) | 0)) | 0)) | 0) + (Math.abs(((((j % 3) | 0) - ((pos % 3) | 0)) | 0)) | 0)) | 0) !== 1)) {
                continue;
            }
            let tile: number = (((((state >> ((Math.imul(3, j) | 0))) | 0)) & 7) | 0);
            let next: number = ((((state ^ (((tile << ((Math.imul(3, j) | 0))) | 0))) | 0) ^ (((tile << ((Math.imul(3, pos) | 0))) | 0))) | 0);
            let word: number = ((next >> 4) | 0);
            let mask: number = ((1 << (((next & 15) | 0))) | 0);
            if (((((seen[word] & mask) | 0)) !== 0)) {
                continue;
            }
            (seen[word] = ((seen[word] | mask) | 0));
            (codes[tail] = next);
            (dist[(tail++)] = ((dist[head] + 1) | 0));
        }
    }
    return ((-1) | 0);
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
