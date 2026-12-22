const Width: number = 6;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 4, 4, 1, 0, 1, 0, 0, 0, 1, 1, 1, 1, 1, 1, 3, 2, 2, 3, 2, 0, 2, 1, 0, 4, 0, 2, 1, 4, 0, 3, 1, 4, 2, 4, 0, 2, 0, 1, 0, 2, 1, 3, 3, 4, 3, 1, 4, 4, 4, 4, 4, 2, 1, 4, 2, 0, 3, 4, 0, 2, 3, 1, 2, 4, 0, 4, 3, 4, 1, 4, 3, 1, 0, 0, 0, 4, 2, 3, 4, 0, 4, 4, 3, 4, 4, 1, 0, 3, 1, 1, 3, 0, 2, 1, 0, 3, 3, 1, 4, 4, 2, 0, 1, 1, 3, 0, 0, 1, 0, 4, 4, 0, 4, 4, 4, 1, 0, 2, 1, 3, 0, 0, 2, 4, 1, 4, 1, 4, 1, 0, 0, 0, 0, 1, 4, 2, 1, 4, 1, 1, 0, 0, 4, 3, 2, 4, 3, 2, 4, 3, 2, 0, 4, 4, 1, 4, 4, 4, 1, 4, 1, 0, 2, 4, 1, 2, 2, 1, 3, 2, 4, 3, 3, 2, 1, 2, 2, 4, 1, 2, 4, 3, 0, 2, 3, 1, 4, 3, 4, 4, 2, 4, 2, 3, 0, 0, 4, 4, 2, 4, 3, 0, 0, 4, 2, 3, 1, 2, 4, 1, 2, 3, 1, 3, 0, 2, 4, 2, 2, 1, 3, 4, 3, 2, 1, 2, 2, 0, 4, 0, 3, 4, 4, 3, 4, 0, 0, 3, 3, 2, 0, 0, 2, 3, 1, 2, 0, 3, 2, 2, 2, 1, 3, 2, 2, 1, 0, 2, 0, 0, 1, 2, 3, 2, 2, 1, 4, 1, 4, 3, 2, 0, 1, 1, 2, 0, 0, 3, 1, 0, 0, 3, 4, 4, 1, 1, 2, 2, 1, 1, 1, 2, 4, 2, 3, 4, 3, 2, 1, 2, 3, 2, 3, 2, 1, 0, 4, 3, 2, 3, 2, 2, 0, 3, 0, 0, 0, 2, 2, 0, 4, 2, 3, 2, 3, 3, 3, 3, 4, 3, 4, 4, 4, 4, 2, 1, 1, 1, 4, 1, 2, 4, 0, 1, 4, 3, 0, 3, 0, 4, 1, 2, 0, 3, 3, 0, 0, 3, 3, 1, 0, 1, 4, 2, 0, 1, 1, 2]);

const Expected: Int32Array = new Int32Array([0, 4096, 256, 1423, 2464, 2048, 4096, 1024, 4096, 4096, 2560, 3328, 4096, 768, 4096, 4096, 2304, 2248, 2944, 4096, 4096, 0, 4096, 1024, 2368, 4096, 3328, 4096, 4096, 3000, 3696, 4096, 3584, 3840, 4096, 3456, 3520, 3648, 3200, 2304, 4096, 0, 3200, 3184, 0, 2248, 4096, 3200, 4096, 1612, 4096, 3272, 3680, 3328, 0, 3984, 4096, 2944, 2560, 4096, 1824, 1024, 2368]);

function Solve(x: Int32Array): number {
    let expected: number = 0;
    for (let open: number = 0; (open < 64); (open = ((open + 1) | 0))) {
        let reachesA: number = ((open & 1) | 0);
        let reachesB: number = ((((((open & 2) | 0)) !== 0) || (((reachesA !== 0) && ((((open & 8) | 0)) !== 0)))) ? 1 : 0);
        if (((((((open & 32) | 0)) === 0) && (!((((((open & 4) | 0)) !== 0) && (reachesA !== 0))))) && (!((((((open & 16) | 0)) !== 0) && (reachesB !== 0)))))) {
            continue;
        }
        let weight: number = 1;
        for (let k: number = 0; (k < 6); (k = ((k + 1) | 0))) {
            (weight = (Math.imul(weight, ((((((open & (((1 << k) | 0))) | 0)) !== 0)) ? x[k] : ((4 - x[k]) | 0))) | 0));
        }
        (expected = ((expected + weight) | 0));
    }
    return expected;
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
