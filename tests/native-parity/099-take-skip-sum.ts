function* skip<T>(source: Iterable<T>, count: number): Iterable<T> { for (const item of source) if (count-- <= 0) yield item; }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function* take<T>(source: Iterable<T>, count: number): Iterable<T> { if (count > 0) for (const item of source) { yield item; if (--count === 0) return; } }

const N: number = 1000000;

const Reps: number = 3000;

function main(): void {
    let data: Int32Array = new Int32Array(N);
    let state: number = 5150;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = (((((((state >>> 10) >>> 0)) % 1000) >>> 0)) | 0));
    }
    let window: bigint = BigInt(0);
    let head: bigint = BigInt(0);
    let tail: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        let r: number = ((rep % 300) | 0);
        let skip: number = (((Math.imul(rep, 1237) | 0) % (((N / 2) | 0))) | 0);
        let take: number = ((((N / 2) | 0) - (Math.imul(r, 100) | 0)) | 0);
        (window = BigInt.asIntN(64, (window + BigInt(sum(take(skip(data, skip), take), 0, (a: number, b: number) => ((a + b) | 0))))));
        (head = BigInt.asIntN(64, (head + BigInt(sum(take(data, (Math.imul(r, 3000) | 0)), 0, (a: number, b: number) => ((a + b) | 0))))));
        (tail = BigInt.asIntN(64, (tail + BigInt(sum(skip(data, ((N - (Math.imul(r, 2000) | 0)) | 0)), 0, (a: number, b: number) => ((a + b) | 0))))));
    }
    console.log(String(window));
    console.log(String(head));
    console.log(String(tail));
    return;
}

main();
