import { compare } from "./collections.ts";

type Key<T> = (value: T) => unknown;
type Direction = 1 | -1;

export class Ordered<T> implements Iterable<T> {
    private readonly source: Iterable<T>;
    private readonly keys: ReadonlyArray<readonly [Key<T>, Direction]>;

    constructor(source: Iterable<T>, keys: ReadonlyArray<readonly [Key<T>, Direction]>) {
        this.source = source;
        this.keys = keys;
    }

    then(key: Key<T>, direction: Direction): Ordered<T> {
        return new Ordered(this.source, [...this.keys, [key, direction]]);
    }

    *[Symbol.iterator](): IterableIterator<T> {
        const values = Array.from(this.source, item => ({ item, keys: this.keys.map(([key]) => key(item)) }));
        values.sort((a, b) => {
            for (let i = 0; i < this.keys.length; i++) {
                const relation = this.keys[i][1] * compare(a.keys[i], b.keys[i]);
                if (relation !== 0) return relation;
            }
            return 0;
        });
        for (const value of values) yield value.item;
    }
}

export function order<T>(source: Iterable<T>, key: Key<T>, direction: Direction): Ordered<T> {
    return new Ordered(source, [[key, direction]]);
}

export function* zip<A, B>(a: Iterable<A>, b: Iterable<B>): Iterable<[A, B]> {
    const right = b[Symbol.iterator]();
    try {
        for (const left of a) {
            const next = right.next();
            if (next.done) return;
            yield [left, next.value];
        }
    } finally {
        right.return?.();
    }
}

export function* zip3<A, B, C>(a: Iterable<A>, b: Iterable<B>, c: Iterable<C>): Iterable<[A, B, C]> {
    for (const [[left, middle], right] of zip(zip(a, b), c)) yield [left, middle, right];
}

export function* repeat<T>(item: T, count: number): Iterable<T> {
    for (let i = 0; i < count; i++) yield item;
}

export function* dictionaryEntries<K, V>(source: Iterable<readonly [K, V]>): Iterable<{ Key: K; Value: V }> {
    for (const [Key, Value] of source) yield { Key, Value };
}

export function single<T>(source: Iterable<T>, predicate: (item: T) => boolean = () => true): T {
    let result!: T;
    let found = false;
    for (const item of source) {
        if (!predicate(item)) continue;
        if (found) throw new RangeError("Sequence has more than one matching element");
        result = item;
        found = true;
    }
    if (!found) throw new RangeError("Sequence has no matching element");
    return result;
}

export function last<T>(source: Iterable<T>, predicate: (item: T) => boolean = () => true): T {
    let result!: T;
    let found = false;
    for (const item of source) {
        if (predicate(item)) {
            result = item;
            found = true;
        }
    }
    if (!found) throw new RangeError("Sequence has no matching element");
    return result;
}

export function lastOrDefault<T>(source: Iterable<T>, fallback: T, predicate: (item: T) => boolean = () => true): T {
    for (const item of source) if (predicate(item)) fallback = item;
    return fallback;
}

export function average(source: Iterable<number | bigint>): number {
    let sum = 0;
    let count = 0;
    for (const item of source) {
        sum += Number(item);
        count++;
    }
    if (count === 0) throw new RangeError("Empty sequence");
    return sum / count;
}

export function elementAt<T>(source: Iterable<T>, index: number): T {
    for (const item of source) {
        if (index-- === 0) return item;
    }
    throw new RangeError("Sequence index out of bounds");
}

export function* indexedSelectMany<T, U, R>(
    source: Iterable<T>, inner: (item: T, index: number) => Iterable<U>, project: (outer: T, inner: U) => R,
): Iterable<R> {
    let index = 0;
    for (const outer of source) {
        for (const item of inner(outer, index++)) yield project(outer, item);
    }
}

export function toDictionary<T, K, V>(
    source: Iterable<T>, key: (value: T) => K, select: (value: T) => V,
): Map<K, V> {
    const result = new Map<K, V>();
    for (const item of source) {
        const id = key(item);
        if (result.has(id)) throw new RangeError("Duplicate dictionary key");
        result.set(id, select(item));
    }
    return result;
}

export function* groupJoin<T, U, K, R>(
    left: Iterable<T>, right: Iterable<U>, leftKey: (value: T) => K, rightKey: (value: U) => K,
    project: (left: T, matches: Iterable<U>) => R,
): Iterable<R> {
    const groups = new Map<K, U[]>();
    for (const item of right) {
        const id = rightKey(item);
        const group = groups.get(id);
        if (group === undefined) groups.set(id, [item]);
        else group.push(item);
    }
    for (const item of left) yield project(item, groups.get(leftKey(item)) ?? []);
}

export function* join<T, U, K, R>(
    left: Iterable<T>, right: Iterable<U>, leftKey: (value: T) => K, rightKey: (value: U) => K,
    project: (left: T, right: U) => R,
): Iterable<R> {
    for (const [outer, matches] of groupJoin(left, right, leftKey, rightKey, (item, group) => [item, group] as const)) {
        for (const item of matches) yield project(outer, item);
    }
}
