const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 32767, 31, 30, 3985, 22588, 17755, 2092, 1090, 9010, 16943, 16491, 32388, 27693, 7753, 5698, 25067, 2929, 15368, 8202, 22389, 10879, 14919, 13622, 30407, 24297, 29530, 15032, 11489, 8625, 14975, 25027, 2048, 17419, 6358, 30105, 17508, 7704, 9020, 26057, 17329, 25686, 4454, 31676, 20913, 5322, 17734, 19590, 19332, 25003, 24320, 5951, 8424, 24364, 7832, 30963, 14410, 10265, 20407, 30357]);

const Expected: Int32Array = new Int32Array([5, 0, 0, ((-1) | 0), 2, ((-1) | 0), ((-1) | 0), ((-1) | 0), 5, ((-1) | 0), ((-1) | 0), ((-1) | 0), 2, ((-1) | 0), 2, 5, ((-1) | 0), ((-1) | 0), 3, ((-1) | 0), ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 3, ((-1) | 0), 2, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 5, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), 2, 0, ((-1) | 0), ((-1) | 0), 2, ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0), ((-1) | 0)]);

function Solve(x: Int32Array): number {
    let wins: Int32Array = new Int32Array(6);
    for (let i: number = 0; (i < 6); (i = ((i + 1) | 0))) {
        (wins[i] = 0);
    }
    let match: number = 0;
    for (let u: number = 0; (u < 6); (u = ((u + 1) | 0))) {
        for (let v: number = ((u + 1) | 0); (v < 6); (v = ((v + 1) | 0)), (match = ((match + 1) | 0))) {
            (() => { const _increment1 = (() => { const _reference2 = wins; const _reference2Index = (((((x[0] & (((1 << match) | 0))) | 0)) !== 0) ? u : v); return { get value(): number { return _reference2[_reference2Index]; }, set value(_reference2Value: number) { _reference2[_reference2Index] = _reference2Value; } }; })(); const prior = _increment1.value; _increment1.value = ((prior + 1) | 0); return _increment1.value; })();
        }
    }
    for (let u: number = 0; (u < 6); (u = ((u + 1) | 0))) {
        if ((wins[u] === 5)) {
            return u;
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
