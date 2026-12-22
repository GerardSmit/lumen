function* range(start: number, count: number): Iterable<number> { for (let i = 0; i < count; i++) yield start + i; }

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function* where<T>(source: Iterable<T>, test: (item: T, i: number) => boolean): Iterable<T> { let i = 0; for (const item of source) if (test(item, i++)) yield item; }

const N: number = 1000000;

const Reps: number = 100;

function main(): void {
    let total: bigint = BigInt(0);
    let squares: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        (total = BigInt.asIntN(64, (total + sum(select(where(range(rep, N), (i: number) => (((((i % 3) | 0) === 0) || (((i % 5) | 0) === 0)))), (i: number) => (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(i)) * BigInt(i))) % BigInt(1000))))), 0n, (a: bigint, b: bigint) => BigInt.asIntN(64, (a + b))))));
        (squares = BigInt.asIntN(64, (squares + sum(select(where(range(1, ((((N / 10) | 0) + rep) | 0)), (i: number) => (((((i & 1) | 0)) === 1))), (i: number) => (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(i)) * BigInt(i))))), 0n, (a: bigint, b: bigint) => BigInt.asIntN(64, (a + b))))));
    }
    console.log(String(total));
    console.log(String(squares));
    return;
}

main();
