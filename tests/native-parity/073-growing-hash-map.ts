class LongCounter {
    keys: BigInt64Array = null!;

    values: Int32Array = null!;

    used: (boolean)[] = null!;

    count: number = 0;

    constructor(capacity: number) {
        (this.keys = new BigInt64Array(capacity));
        (this.values = new Int32Array(capacity));
        (this.used = new Array<boolean>(capacity).fill(false));
    }

    get Count(): number { return this.count; }

    get Capacity(): number { return this.keys.length; }

    static Hash(key: bigint): number {
        return (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (BigInt.asUintN(64, (BigInt.asUintN(64, key) * 11400714819323198485n)) >> BigInt(32 & 63)))))) >>> 0);
    }

    SlotOf(key: bigint): number {
        let mask: number = ((this.keys.length - 1) | 0);
        let slot: number = ((((LongCounter.Hash(key) & (mask >>> 0)) >>> 0)) | 0);
        while ((this.used[slot] && (this.keys[slot] !== key))) {
            (slot = (((((slot + 1) | 0)) & mask) | 0));
        }
        return slot;
    }

    Grow(): void {
        let oldKeys: BigInt64Array = this.keys;
        let oldValues: Int32Array = this.values;
        let oldUsed: (boolean)[] = this.used;
        (this.keys = new BigInt64Array((Math.imul(oldKeys.length, 2) | 0)));
        (this.values = new Int32Array((Math.imul(oldKeys.length, 2) | 0)));
        (this.used = new Array<boolean>((Math.imul(oldKeys.length, 2) | 0)).fill(false));
        for (let i: number = 0; (i < oldKeys.length); (i = ((i + 1) | 0))) {
            if (oldUsed[i]) {
                let slot: number = this.SlotOf(oldKeys[i]);
                (this.used[slot] = true);
                (this.keys[slot] = oldKeys[i]);
                (this.values[slot] = oldValues[i]);
            }
        }
    }

    Add(key: bigint, delta: number): void {
        if (((Math.imul(2, (((this.count + 1) | 0))) | 0) > this.keys.length)) {
            this.Grow();
        }
        let slot: number = this.SlotOf(key);
        if ((!this.used[slot])) {
            (this.used[slot] = true);
            (this.keys[slot] = key);
            (this.values[slot] = 0);
            (this.count = ((this.count + 1) | 0));
        }
        (this.values[slot] = ((this.values[slot] + delta) | 0));
    }

    TryGetValue(key: bigint, value: { value: number }): boolean {
        let slot: number = this.SlotOf(key);
        if ((!this.used[slot])) {
            (value.value = 0);
            return false;
        }
        (value.value = this.values[slot]);
        return true;
    }
}

const Operations: number = 2000000;

const KeyRange: number = 400000;

function main(): void {
    let map: LongCounter = new LongCounter(8);
    let seed: number = 4242;
    for (let i: number = 0; (i < Operations); (i = ((i + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        let r: number = ((seed >>> 8) >>> 0);
        let key: bigint = BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((r % KeyRange) >>> 0)))) * BigInt(1000003))) + BigInt((BigInt(((r & 7) >>> 0))))));
        map.Add(key, ((((((r & 15) >>> 0)) | 0) + 1) | 0));
    }
    let total: bigint = BigInt(0);
    let found: number = 0;
    let maxValue: number = 0;
    for (let k: number = 0; (k < KeyRange); (k = ((k + 1) | 0))) {
        for (let t: number = 0; (t < 8); (t = ((t + 3) | 0))) {
            let v: number = 0;
            if (map.TryGetValue(BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(k)) * BigInt(1000003))) + BigInt(t))), { get value(): number { return v; }, set value(_reference1Value: number) { v = _reference1Value; } })) {
                (found = ((found + 1) | 0));
                (total = BigInt.asIntN(64, (total + BigInt(v))));
                if ((v > maxValue)) {
                    (maxValue = v);
                }
            }
        }
    }
    console.log(String(map.Count));
    console.log(String(map.Capacity));
    console.log(String(found));
    console.log(String(total));
    console.log(String(maxValue));
    return;
}

main();
