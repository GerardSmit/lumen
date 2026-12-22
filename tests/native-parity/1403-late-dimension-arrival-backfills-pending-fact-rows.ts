import * as _dotnetCollections from "./support/collections.ts";

function* select<T, R>(source: Iterable<T>, map: (item: T, i: number) => R): Iterable<R> { let i = 0; for (const item of source) yield map(item, i++); }

function sum<T extends number | bigint>(source: Iterable<T>, zero: T, add: (a: T, b: T) => T): T { let total = zero; for (const item of source) total = add(total, item); return total; }

function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let dimensions: Map<number, number> = new Map<number, number>();
    let backlog: Map<number, (number)[]> = new Map<number, (number)[]>();
    for (let i: number = 0; (i < a.length); (i = ((i + 1) | 0))) {
        let key: number = a[i];
        if ((b[i] < 0)) {
            dimensions.set(key, i);
            let queue: (number)[] = null!;
            if (_dotnetCollections.tryGet(backlog, key, { get value(): (number)[] { return queue; }, set value(_reference1Value: (number)[]) { queue = _reference1Value; } }, null!, true)) {
                let row: number = 0;
                while (_dotnetCollections.tryTake(queue, { get value(): number { return row; }, set value(_reference2Value: number) { row = _reference2Value; } }, 0, true, true)) {
                    result.push(...Array.from(new Int32Array([row, i])));
                }
            }
        }
        else {
            let dimension: number = 0;
            if (_dotnetCollections.tryGet(dimensions, key, { get value(): number { return dimension; }, set value(_reference3Value: number) { dimension = _reference3Value; } }, 0)) {
                result.push(...Array.from(new Int32Array([i, dimension])));
            }
            else {
                let queue: (number)[] = null!;
                if ((!_dotnetCollections.tryGet(backlog, key, { get value(): (number)[] { return queue; }, set value(_reference4Value: (number)[]) { queue = _reference4Value; } }, null!))) {
                    backlog.set(key, (queue = []));
                }
                queue.push(i);
            }
        }
    }
    result.push(sum(select(backlog.values(), (queue: (number)[]) => (queue.length)), 0, (a: number, b: number) => ((a + b) | 0)));
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([]), new Int32Array([])], [new Int32Array([0]), new Int32Array([0])], [new Int32Array([2, 2, 2, 2]), new Int32Array([0, 2, 4, 0])], [new Int32Array([0, 2, 2, 4, 4, 4, 7, 7]), new Int32Array([2, 2, 3, 3, 3, 5, 5, 8])], [new Int32Array([8, 3, 4, 2, 0, 9, 7, 3, 2, 2, 1, ((-1) | 0)]), new Int32Array([9, 0, 8, 7, 1, 2, ((-1) | 0), ((-1) | 0), 3, 8, 9, 2])], [new Int32Array([((-9) | 0), ((-8) | 0), ((-7) | 0), ((-6) | 0), ((-5) | 0), ((-4) | 0), ((-3) | 0), ((-2) | 0), ((-1) | 0), 0, 1, 2, 3, 4, 5, 6, 7, 8]), new Int32Array([8, 7, 6, 5, 4, 3, 2, 1, 0, ((-1) | 0), ((-2) | 0), ((-3) | 0), ((-4) | 0), ((-5) | 0), ((-6) | 0), ((-7) | 0), ((-8) | 0), ((-9) | 0)])], [new Int32Array([((-12) | 0), ((-11) | 0), ((-10) | 0), ((-9) | 0), ((-8) | 0), ((-7) | 0), ((-6) | 0), ((-5) | 0), ((-4) | 0), ((-3) | 0), ((-2) | 0), ((-1) | 0), 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), new Int32Array([((-12) | 0), ((-11) | 0), ((-10) | 0), ((-9) | 0), ((-8) | 0), ((-7) | 0), ((-6) | 0), ((-5) | 0), ((-4) | 0), ((-3) | 0), ((-2) | 0), ((-1) | 0), 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])], [new Int32Array([6, 2, 4, 3, 5, ((-4) | 0), 3, 5, ((-1) | 0)]), new Int32Array([0, 5, 4, 7, ((-4) | 0), 7, 4, 0, 4])], [new Int32Array([4, 1, 2, 5, ((-2) | 0), 0, 6, 4, 2, 6, 4, ((-2) | 0), 2, 2, ((-4) | 0), 3]), new Int32Array([7, 3, ((-3) | 0), ((-4) | 0), 1, 0, 3, 5, 2, 2, ((-5) | 0), ((-3) | 0), 8, 6, ((-3) | 0), 7])], [new Int32Array([((-4) | 0), 7, 6, 0, ((-3) | 0), ((-2) | 0), 5, 1, 8, 3, ((-3) | 0), 4, ((-3) | 0), 7, ((-3) | 0), ((-2) | 0), 2, 1, 4, ((-2) | 0), ((-3) | 0), 0, ((-3) | 0), 6]), new Int32Array([((-2) | 0), 7, 7, 0, 7, ((-3) | 0), ((-1) | 0), 4, ((-4) | 0), 8, 2, 1, 1, 1, ((-2) | 0), 6, ((-1) | 0), 6, 5, ((-2) | 0), ((-3) | 0), 5, 2, 0])], [new Int32Array([0, 6, 8, 6, ((-4) | 0), 2, ((-3) | 0), 4, 6, ((-2) | 0), 2, 1, ((-3) | 0), 4, ((-4) | 0), ((-4) | 0), 5, 6, 5, 6, 3, 7, ((-3) | 0), 7, 8, 4, 5, ((-1) | 0), ((-2) | 0), 8, 3]), new Int32Array([((-3) | 0), 5, ((-4) | 0), 2, ((-4) | 0), 2, 2, ((-5) | 0), 3, 2, ((-3) | 0), ((-3) | 0), ((-1) | 0), 4, ((-5) | 0), 4, 0, 2, 2, 4, ((-4) | 0), ((-5) | 0), 2, 1, 5, 0, 3, 1, 3, 8, 7])], [new Int32Array([7, ((-1) | 0), 6, 5, ((-5) | 0), 0, 7, 3, ((-3) | 0), 7, ((-4) | 0), 7, ((-1) | 0), ((-4) | 0), 4, 2, 4, ((-5) | 0), 0, 5, 7, 2, ((-1) | 0), ((-4) | 0), 8, 8, 1, ((-1) | 0), ((-2) | 0), 6, 6]), new Int32Array([((-3) | 0), 7, ((-3) | 0), ((-4) | 0), ((-5) | 0), 6, 8, 3, 5, 2, 2, ((-5) | 0), ((-3) | 0), 5, 0, 7, 6, ((-1) | 0), 2, 6, ((-4) | 0), 8, ((-4) | 0), 4, 1, ((-4) | 0), 0, 6, 4, 1, 1])], [new Int32Array([0, ((-2) | 0), ((-3) | 0), 7, ((-5) | 0), ((-1) | 0), 0, ((-2) | 0), ((-2) | 0), 5, ((-1) | 0), ((-5) | 0), ((-5) | 0), ((-1) | 0), 5, 2, ((-2) | 0), ((-3) | 0), ((-5) | 0), 1, ((-1) | 0), ((-4) | 0), 2, 4, ((-3) | 0), 1, ((-1) | 0), 2, 1, 3, 8]), new Int32Array([((-3) | 0), 2, 1, ((-4) | 0), ((-4) | 0), 6, 3, 6, ((-1) | 0), ((-2) | 0), 4, ((-5) | 0), ((-5) | 0), ((-4) | 0), 6, 4, ((-2) | 0), ((-3) | 0), 3, 2, 8, 7, 6, 8, 4, 4, 0, 8, ((-1) | 0), 1, 5])], [new Int32Array([((-4) | 0), ((-5) | 0), ((-4) | 0), ((-5) | 0), 6, ((-1) | 0), 3, ((-2) | 0), 0, 3, ((-3) | 0), 5, 8, 7, 3, ((-5) | 0), 8, 4, ((-5) | 0), ((-4) | 0), 1, 3, 2, ((-5) | 0), 6, 8, 1, 2, ((-2) | 0), ((-5) | 0), 3]), new Int32Array([((-3) | 0), 1, 4, ((-5) | 0), ((-5) | 0), 6, 2, 5, 5, 4, 6, ((-5) | 0), 2, 3, ((-5) | 0), ((-5) | 0), ((-4) | 0), ((-1) | 0), 3, 1, 1, 2, 0, 7, ((-3) | 0), 5, ((-4) | 0), 1, 3, 0, ((-2) | 0)])], [new Int32Array([((-3) | 0), ((-2) | 0), 7, 0, 0, ((-5) | 0), 5, 4, 0, 8, ((-3) | 0), ((-2) | 0), 1, 1, 3, 2, ((-1) | 0), 4, ((-4) | 0), 6, 0, ((-4) | 0), ((-3) | 0), 2, 0, 4, 6, 4, ((-3) | 0), ((-4) | 0), 6]), new Int32Array([2, 7, ((-4) | 0), ((-4) | 0), ((-5) | 0), ((-4) | 0), 4, 0, ((-3) | 0), 1, 5, 1, ((-5) | 0), 2, 2, 8, ((-5) | 0), ((-5) | 0), ((-2) | 0), ((-5) | 0), 8, 1, 5, 6, ((-3) | 0), 7, 4, 8, 6, 7, 7])]];

function main(): void {
    let hash: number = 2166136261;
    for (const [a, b] of Fixtures) {
        let result: (number)[] = Run(a, b);
        (hash = (Math.imul((((hash ^ (result.length >>> 0)) >>> 0)), 16777619) >>> 0));
        for (const value of result) {
            (hash = (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(hash));
    return;
}

main();
