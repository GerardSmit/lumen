function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

const N: number = 1000000;

const Reps: number = 150;

function main(): void {
    let data: Int32Array = new Int32Array(N);
    let state: number = 6502;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        (data[i] = (((((((state >>> 16) >>> 0)) % 10000) >>> 0)) | 0));
    }
    let weighted: bigint = BigInt(0);
    let rises: bigint = BigInt(0);
    let lastValue: number = 0;
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        let mapped: Int32Array = new Int32Array(Array.from(select(data, (x: number) => ((((Math.imul(x, 3) | 0) + rep) | 0)))));
        for (let i: number = 0; (i < mapped.length); (i = ((i + 1) | 0))) {
            (weighted = BigInt.asIntN(64, (weighted + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(mapped[i])) * BigInt((BigInt(((i & 7) | 0)))))))));
        }
        for (let i: number = 1; (i < mapped.length); (i = ((i + 1) | 0))) {
            if ((mapped[i] > mapped[((i - 1) | 0)])) {
                (rises = BigInt.asIntN(64, (rises + 1n)));
            }
        }
        (lastValue = mapped[((((mapped.length - 1) | 0) - rep) | 0)]);
    }
    console.log(String(weighted));
    console.log(String(rises));
    console.log(String(lastValue));
    return;
}

main();
