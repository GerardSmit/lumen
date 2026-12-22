function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

const N: number = 1000000;

const Reps: number = 60;

function main(): void {
    let data: Float64Array = new Float64Array(N);
    let state: number = 777;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        (data[i] = (((((((state >>> 16) >>> 0)) % 10000) >>> 0)) / 100));
    }
    let total: number = 0;
    let energy: number = 0;
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        let scale: number = (1 + (rep * 0.001));
        (total = (total + sum(select(data, (x: number) => (((x * scale) + 0.5))), 0, (a: number, b: number) => (a + b))));
        (energy = (energy + sum(select(data, (x: number) => (((x * x) * 0.5))), 0, (a: number, b: number) => (a + b))));
    }
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((total * 1000)))))));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((energy * 1000)))))));
    console.log(((total > energy) ? "True" : "False"));
    return;
}

main();
