import * as _dotnetSequence from "./support/sequence.ts";

function* defaultIfEmpty<T>(source: Iterable<T>, value: T): Iterable<T> { let found = false; for (const item of source) { found = true; yield item; } if (!found) yield value; }

function first<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): T { for (const item of source) if (test(item)) return item; throw new Error("Sequence has no matching element"); }

function* range(start: number, count: number): Iterable<number> { for (let i = 0; i < count; i++) yield start + i; }

function* where<T>(source: Iterable<T>, test: (item: T, i: number) => boolean): Iterable<T> { let i = 0; for (const item of source) if (test(item, i++)) yield item; }

function* zip<A, B, R>(a: Iterable<A>, b: Iterable<B>, project: (first: A, second: B) => R): Iterable<R> {
    const right = b[Symbol.iterator]();
    try {
        for (const left of a) {
            const next = right.next();
            if (next.done) return;
            yield project(left, next.value);
        }
    } finally {
        right.return?.();
    }
}

function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let marks: ([number, number, number])[] = Array.from(zip(a, b, (x: number, y: number) => ([(((((x + 12) | 0)) % 8) | 0), ((1 + (((((y + 12) | 0)) % 4) | 0)) | 0), (((((y + 12) | 0)) / 4) | 0)])));
    for (let j: number = 0; (j < 8); (j = ((j + 1) | 0))) {
        let record: number = first(defaultIfEmpty(_dotnetSequence.order(where(range(0, marks.length), (i: number) => (((j >= marks[i].Begin) && (j < ((marks[i].Begin + marks[i].Width) | 0))))), (i: number) => (marks[i].Priority), -1).then((i: number) => (i), -1), ((-1) | 0)));
        result.push(record);
    }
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
