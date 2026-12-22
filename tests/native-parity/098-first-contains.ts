function first<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): T { for (const item of source) if (test(item)) return item; throw new Error("Sequence has no matching element"); }

function firstOrDefault<T>(source: Iterable<T>, fallback: T, test: (value: T) => boolean = () => true): T { for (const item of source) if (test(item)) return item; return fallback; }

const N: number = 1000000;

const Queries: number = 400;

function main(): void {
    let data: Int32Array = new Int32Array(N);
    let state: number = 99991;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        (data[i] = ((((((state >>> 4) >>> 0)) | 0) % 10000000) | 0));
    }
    let found: number = 0;
    let firstSum: bigint = BigInt(0);
    let defaultSum: bigint = BigInt(0);
    let misses: number = 0;
    for (let q: number = 0; (q < Queries); (q = ((q + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        let target: number = ((((((state >>> 4) >>> 0)) | 0) % 10000000) | 0);
        if (data.includes(target)) {
            (found = ((found + 1) | 0));
        }
        let bound: number = ((9000000 + (Math.imul(q, 2000) | 0)) | 0);
        (firstSum = BigInt.asIntN(64, (firstSum + BigInt(first(data, (x: number) => ((x > bound)))))));
        let key: number = (((Math.imul(q, 37) | 0) % 200000) | 0);
        let hit: number = firstOrDefault(data, 0, (x: number) => ((((x % 200000) | 0) === key)));
        if ((hit === 0)) {
            (misses = ((misses + 1) | 0));
        }
        (defaultSum = BigInt.asIntN(64, (defaultSum + BigInt(hit))));
    }
    console.log(String(found));
    console.log(String(firstSum));
    console.log(String(defaultSum));
    console.log(String(misses));
    return;
}

main();
