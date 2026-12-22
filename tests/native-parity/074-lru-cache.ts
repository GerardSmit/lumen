class Entry {
    Key: number = 0;

    Value: number = 0;

    Prev: number = 0;

    Next: number = 0;

    Chain: number = 0;

    cloneValue(): Entry { return Object.assign(Object.create(Entry.prototype) as Entry, { Key: this.Key, Value: this.Value, Prev: this.Prev, Next: this.Next, Chain: this.Chain }); }
}

class LruCache {
    entries: (Entry)[] = null!;

    buckets: Int32Array = null!;

    count: number = 0;

    head: number = ((-1) | 0);

    tail: number = ((-1) | 0);

    constructor(capacity: number, bucketCount: number) {
        (this.entries = Array.from({ length: capacity }, () => new Entry()));
        (this.buckets = new Int32Array(bucketCount));
        for (let b: number = 0; (b < this.buckets.length); (b = ((b + 1) | 0))) {
            (this.buckets[b] = ((-1) | 0));
        }
    }

    get First(): number { return this.head; }

    NextOf(i: number): number {
        return this.entries[i].Next;
    }

    KeyAt(i: number): number {
        return this.entries[i].Key;
    }

    static BucketOf(key: number): number {
        return ((((((Math.imul((key >>> 0), 2654435761) >>> 0)) >>> 19) >>> 0)) | 0);
    }

    Unlink(i: number): void {
        let e: { value: Entry } = (() => { const _reference1 = this.entries; const _reference1Index = i; return { get value(): Entry { return _reference1[_reference1Index]; }, set value(_reference1Value: Entry) { _reference1[_reference1Index] = _reference1Value; } }; })();
        if ((e.value.Prev >= 0)) {
            (this.entries[e.value.Prev].Next = e.value.Next);
        }
        else {
            (this.head = e.value.Next);
        }
        if ((e.value.Next >= 0)) {
            (this.entries[e.value.Next].Prev = e.value.Prev);
        }
        else {
            (this.tail = e.value.Prev);
        }
    }

    PushFront(i: number): void {
        let e: { value: Entry } = (() => { const _reference2 = this.entries; const _reference2Index = i; return { get value(): Entry { return _reference2[_reference2Index]; }, set value(_reference2Value: Entry) { _reference2[_reference2Index] = _reference2Value; } }; })();
        (e.value.Prev = ((-1) | 0));
        (e.value.Next = this.head);
        if ((this.head >= 0)) {
            (this.entries[this.head].Prev = i);
        }
        else {
            (this.tail = i);
        }
        (this.head = i);
    }

    Find(key: number): number {
        let i: number = this.buckets[LruCache.BucketOf(key)];
        while (((i >= 0) && (this.entries[i].Key !== key))) {
            (i = this.entries[i].Chain);
        }
        return i;
    }

    RemoveFromBucket(i: number): void {
        let b: number = LruCache.BucketOf(this.entries[i].Key);
        if ((this.buckets[b] === i)) {
            (this.buckets[b] = this.entries[i].Chain);
            return;
        }
        let at: number = this.buckets[b];
        while ((this.entries[at].Chain !== i)) {
            (at = this.entries[at].Chain);
        }
        (this.entries[at].Chain = this.entries[i].Chain);
    }

    TryGet(key: number, value: { value: number }): boolean {
        let i: number = this.Find(key);
        if ((i < 0)) {
            (value.value = 0);
            return false;
        }
        this.Unlink(i);
        this.PushFront(i);
        (value.value = this.entries[i].Value);
        return true;
    }

    Put(key: number, value: number): boolean {
        let evicted: boolean = false;
        let i: number = 0;
        if ((this.count < this.entries.length)) {
            (i = (this.count++));
        }
        else {
            (i = this.tail);
            this.Unlink(i);
            this.RemoveFromBucket(i);
            (evicted = true);
        }
        (this.entries[i].Key = key);
        (this.entries[i].Value = value);
        let b: number = LruCache.BucketOf(key);
        (this.entries[i].Chain = this.buckets[b]);
        (this.buckets[b] = i);
        this.PushFront(i);
        return evicted;
    }
}

const Capacity: number = 4096;

const Buckets: number = 8192;

const Requests: number = 3000000;

function main(): void {
    let cache: LruCache = new LruCache(Capacity, Buckets);
    let seed: number = 555;
    let hits: number = 0;
    let misses: number = 0;
    let evictions: number = 0;
    let checksum: bigint = BigInt(0);
    for (let r: number = 0; (r < Requests); (r = ((r + 1) | 0))) {
        (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
        let x: number = ((seed >>> 8) >>> 0);
        let key: number = (((((x & 3) >>> 0)) === 0) ? ((((x % 100000) >>> 0)) | 0) : (((((((x >>> 3) >>> 0)) % 6000) >>> 0)) | 0));
        let value: number = 0;
        if (cache.TryGet(key, { get value(): number { return value; }, set value(_reference3Value: number) { value = _reference3Value; } })) {
            (hits = ((hits + 1) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt(value))));
        }
        else {
            (misses = ((misses + 1) | 0));
            if (cache.Put(key, (((Math.imul(key, 7) | 0) + ((r % 13) | 0)) | 0))) {
                (evictions = ((evictions + 1) | 0));
            }
        }
    }
    let order: bigint = BigInt(0);
    let n: number = 0;
    for (let i: number = cache.First; ((i >= 0) && (n < 100)); (i = cache.NextOf(i)), (n = ((n + 1) | 0))) {
        (order = BigInt.asIntN(64, (BigInt.asIntN(64, (order * BigInt(31))) + BigInt(cache.KeyAt(i)))));
    }
    console.log(String(hits));
    console.log(String(misses));
    console.log(String(evictions));
    console.log(String(checksum));
    console.log(String(order));
    return;
}

main();
