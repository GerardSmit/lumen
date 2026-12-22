type Ref<T> = { value: T };

export function tryGet<K, V>(map: Map<K, V>, key: K, target: Ref<V>, fallback: V, remove = false): boolean {
    const found = map.has(key);
    target.value = found ? map.get(key)! : fallback;
    if (remove && found) map.delete(key);
    return found;
}

export function tryTake<T>(source: T[], target: Ref<T>, fallback: T, queue: boolean, remove: boolean): boolean {
    if (source.length === 0) {
        target.value = fallback;
        return false;
    }
    target.value = remove ? (queue ? source.shift()! : source.pop()!) : source[queue ? 0 : source.length - 1];
    return true;
}

export function removeAll<T>(source: T[], test: (item: T) => boolean): number {
    let next = 0;
    const length = source.length;
    for (let i = 0; i < length; i++) if (!test(source[i])) source[next++] = source[i];
    source.length = next;
    return length - next;
}

export function symmetricExcept<T>(target: Set<T>, source: Iterable<T>): void {
    for (const item of new Set(source)) if (!target.delete(item)) target.add(item);
}

export function compare(a: unknown, b: unknown): number {
    if (a === b) return 0;
    if (a === null) return -1;
    if (b === null) return 1;
    if (Array.isArray(a) && Array.isArray(b)) {
        for (let i = 0; i < Math.min(a.length, b.length); i++) {
            const order = compare(a[i], b[i]);
            if (order !== 0) return order;
        }
        return a.length - b.length;
    }
    if (typeof a === "number" && typeof b === "number") {
        if (Number.isNaN(a)) return Number.isNaN(b) ? 0 : -1;
        if (Number.isNaN(b)) return 1;
        return a < b ? -1 : 1;
    }
    if (typeof a === "string" && typeof b === "string") return a < b ? -1 : 1;
    if (typeof a === "boolean" && typeof b === "boolean") return Number(a) - Number(b);
    if (typeof a === "bigint" && typeof b === "bigint") return a < b ? -1 : 1;
    throw new TypeError("Values are not comparable");
}

export function binarySearch<T>(source: ArrayLike<T>, item: T, start = 0, count = source.length): number {
    let lo = start;
    let hi = start + count - 1;
    while (lo <= hi) {
        const mid = lo + ((hi - lo) >>> 1);
        const order = compare(source[mid], item);
        if (order === 0) return mid;
        if (order < 0) lo = mid + 1;
        else hi = mid - 1;
    }
    return ~lo;
}

export function findLastIndex<T>(source: ArrayLike<T>, test: (value: T) => boolean): number {
    for (let i = source.length - 1; i >= 0; i--) if (test(source[i])) return i;
    return -1;
}

export function elementOrDefault<T>(source: Iterable<T>, index: number, fallback: T, fromEnd: boolean): T {
    const values = Array.from(source);
    return values[fromEnd ? values.length - ~index : index] ?? fallback;
}

export function copy<T>(source: ArrayLike<T>, sourceStart: number, target: { [key: number]: T },
                        targetStart: number, length: number): void {
    const selected = Array.from(source).slice(sourceStart, sourceStart + length);
    for (let i = 0; i < selected.length; i++) target[targetStart + i] = selected[i];
}

export class LinkedListNode<T> {
    readonly Value: T;
    Next: LinkedListNode<T> | null = null;
    Previous: LinkedListNode<T> | null = null;

    constructor(value: T) { this.Value = value; }
}

export class LinkedList<T> implements Iterable<T> {
    First: LinkedListNode<T> | null = null;
    Last: LinkedListNode<T> | null = null;
    Count = 0;

    AddLast(value: T): LinkedListNode<T> {
        const node = new LinkedListNode(value);
        node.Previous = this.Last;
        if (this.Last) this.Last.Next = node;
        else this.First = node;
        this.Last = node;
        this.Count++;
        return node;
    }

    AddFirst(value: T): LinkedListNode<T> {
        const node = new LinkedListNode(value);
        node.Next = this.First;
        if (this.First) this.First.Previous = node;
        else this.Last = node;
        this.First = node;
        this.Count++;
        return node;
    }

    Remove(node: LinkedListNode<T>): void {
        if (node.Previous) node.Previous.Next = node.Next;
        else this.First = node.Next;
        if (node.Next) node.Next.Previous = node.Previous;
        else this.Last = node.Previous;
        node.Next = node.Previous = null;
        this.Count--;
    }

    RemoveFirst(): void { if (this.First) this.Remove(this.First); }
    RemoveLast(): void { if (this.Last) this.Remove(this.Last); }

    *[Symbol.iterator](): IterableIterator<T> {
        for (let node = this.First; node !== null; node = node.Next) yield node.Value;
    }
}

export class PriorityQueue<T, P> {
    private entries: { item: T; priority: P }[] = [];

    get Count(): number { return this.entries.length; }

    Enqueue(item: T, priority: P): void {
        let index = this.entries.length;
        const entry = { item, priority };
        this.entries.push(entry);
        while (index > 0) {
            const parent = (index - 1) >>> 2;
            if (compare(priority, this.entries[parent].priority) >= 0) break;
            this.entries[index] = this.entries[parent];
            index = parent;
        }
        this.entries[index] = entry;
    }

    Dequeue(): T {
        if (this.entries.length === 0) throw new RangeError("Empty priority queue");
        const first = this.entries[0];
        const last = this.entries.pop()!;
        if (this.entries.length === 0) return first.item;
        let index = 0;
        for (;;) {
            const child = index * 4 + 1;
            if (child >= this.entries.length) break;
            let minimum = child;
            for (let i = child + 1; i < Math.min(child + 4, this.entries.length); i++) {
                if (compare(this.entries[i].priority, this.entries[minimum].priority) < 0) minimum = i;
            }
            if (compare(last.priority, this.entries[minimum].priority) <= 0) break;
            this.entries[index] = this.entries[minimum];
            index = minimum;
        }
        this.entries[index] = last;
        return first.item;
    }

    TryPeek(item: Ref<T>, priority: Ref<P>, emptyItem: T, emptyPriority: P): boolean {
        const first = this.entries[0];
        item.value = first ? first.item : emptyItem;
        priority.value = first ? first.priority : emptyPriority;
        return first !== undefined;
    }

    TryDequeue(item: Ref<T>, priority: Ref<P>, emptyItem: T, emptyPriority: P): boolean {
        if (!this.TryPeek(item, priority, emptyItem, emptyPriority)) return false;
        this.Dequeue();
        return true;
    }
}

type Entry<K, V> = { Key: K; Value: V };

export class OrderedDictionary<K, V> {
    private entries: Entry<K, V>[] = [];

    get Count(): number { return this.entries.length; }
    Add(key: K, value: V): void { this.Insert(this.entries.length, key, value); }
    GetAt(index: number): Entry<K, V> { return this.entries[index]; }
    RemoveAt(index: number): void { this.entries.splice(index, 1); }
    Insert(index: number, key: K, value: V): void {
        if (this.entries.some(entry => entry.Key === key)) throw new Error("Duplicate key");
        this.entries.splice(index, 0, { Key: key, Value: value });
    }
}

export class SortedList<K, V> {
    private entries = new Map<K, V>();
    get Count(): number { return this.entries.size; }
    get Keys(): K[] { return Array.from(this.entries.keys()).sort(compare); }
    get Values(): V[] { return this.Keys.map(key => this.entries.get(key)!); }
    get(key: K): V | undefined { return this.entries.get(key); }
    set(key: K, value: V): void { this.entries.set(key, value); }
    has(key: K): boolean { return this.entries.has(key); }
    RemoveAt(index: number): void { this.entries.delete(this.Keys[index]); }
    Add(key: K, value: V): void {
        if (this.entries.has(key)) throw new Error("Duplicate key");
        this.entries.set(key, value);
    }
}

export class SortedSet<T> implements Iterable<T> {
    private readonly values: Set<T>;
    private readonly lower?: T;
    private readonly upper?: T;

    constructor(values = new Set<T>(), lower?: T, upper?: T) {
        this.values = values;
        this.lower = lower;
        this.upper = upper;
    }

    get Count(): number { return Array.from(this).length; }
    Add(value: T): boolean {
        if (!this.inRange(value)) throw new RangeError("Value outside the set view");
        if (this.values.has(value)) return false;
        this.values.add(value);
        return true;
    }
    Remove(value: T): boolean { return this.inRange(value) && this.values.delete(value); }
    GetViewBetween(lower: T, upper: T): SortedSet<T> { return new SortedSet(this.values, lower, upper); }

    *[Symbol.iterator](): IterableIterator<T> {
        for (const value of [...this.values].sort(compare)) {
            if (this.inRange(value)) yield value;
        }
    }

    private inRange(value: T): boolean {
        return (this.lower === undefined || compare(value, this.lower) >= 0) &&
            (this.upper === undefined || compare(value, this.upper) <= 0);
    }
}

export class WeakTable<K extends object, V> {
    private entries = new WeakMap<K, V>();

    GetValue(key: K, create: (key: K) => V): V {
        if (this.entries.has(key)) return this.entries.get(key)!;
        const value = create(key);
        this.entries.set(key, value);
        return value;
    }

    Remove(key: K): boolean { return this.entries.delete(key); }
    TryGetValue(key: K, target: Ref<V>, fallback: V): boolean {
        const present = this.entries.has(key);
        target.value = present ? this.entries.get(key)! : fallback;
        return present;
    }
}

export class TupleMap<K extends readonly unknown[], V> {
    private entries = new Map<string, [K, V]>();

    constructor(items: readonly (readonly [K, V])[] = []) {
        for (const [key, value] of items) this.set(key, value);
    }

    get size(): number { return this.entries.size; }
    has(key: K): boolean { return this.entries.has(this.encode(key)); }
    get(key: K): V | undefined { return this.entries.get(this.encode(key))?.[1]; }
    set(key: K, value: V): void {
        const encoded = this.encode(key);
        const existing = this.entries.get(encoded);
        if (existing === undefined) this.entries.set(encoded, [key, value]);
        else existing[1] = value;
    }
    delete(key: K): boolean { return this.entries.delete(this.encode(key)); }

    *keys(): IterableIterator<K> { for (const [key] of this) yield key; }
    *values(): IterableIterator<V> { for (const [, value] of this) yield value; }
    *[Symbol.iterator](): IterableIterator<[K, V]> {
        for (const [key, value] of this.entries.values()) yield [key, value];
    }

    private encode(key: K): string {
        return JSON.stringify(key, (_, value) => typeof value === "bigint" ? { bigint: String(value) } : value);
    }
}
