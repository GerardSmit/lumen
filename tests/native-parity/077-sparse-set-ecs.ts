class Motion {
    X: number = 0;

    Y: number = 0;

    Vx: number = 0;

    Vy: number = 0;

    cloneValue(): Motion { return Object.assign(Object.create(Motion.prototype) as Motion, { X: this.X, Y: this.Y, Vx: this.Vx, Vy: this.Vy }); }
}

class ComponentStore<T> {
    sparse: Int32Array = null!;

    dense: Int32Array = null!;

    items: (T)[] = null!;

    count: number = 0;

    constructor(maxEntities: number) {
        (this.sparse = new Int32Array(maxEntities));
        (this.dense = new Int32Array(maxEntities));
        (this.items = new Array<T>(maxEntities).fill((undefined as T)));
    }

    get Count(): number { return this.count; }

    Contains(entity: number): boolean {
        let i: number = this.sparse[entity];
        return ((i < this.count) && (this.dense[i] === entity));
    }

    Add(entity: number): { value: T } {
        let i: number = (this.count++);
        (this.sparse[entity] = i);
        (this.dense[i] = entity);
        return (() => { const _reference1 = this.items; const _reference1Index = i; return { get value(): T { return _reference1[_reference1Index]; }, set value(_reference1Value: T) { _reference1[_reference1Index] = _reference1Value; } }; })();
    }

    Remove(entity: number): void {
        let i: number = this.sparse[entity];
        let last: number = this.dense[(this.count = ((this.count - 1) | 0))];
        (this.dense[i] = last);
        (this.sparse[last] = i);
        (this.items[i] = this.items[this.count]);
    }

    EntityAt(index: number): number {
        return this.dense[index];
    }

    At(index: number): { value: T } {
        return (() => { const _reference2 = this.items; const _reference2Index = index; return { get value(): T { return _reference2[_reference2Index]; }, set value(_reference2Value: T) { _reference2[_reference2Index] = _reference2Value; } }; })();
    }

    Get(entity: number): { value: T } {
        return (() => { const _reference3 = this.items; const _reference3Index = this.sparse[entity]; return { get value(): T { return _reference3[_reference3Index]; }, set value(_reference3Value: T) { _reference3[_reference3Index] = _reference3Value; } }; })();
    }
}

const MaxEntities: number = 65536;

const Ticks: number = 3000;

const SpawnsPerTick: number = 24;

const CullsPerTick: number = 16;

const World: number = ((1 << 20) | 0);

const Hazard: number = ((1 << 17) | 0);

let seed: number = 1234567;

function NextRandom(): number {
    (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
    (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
    return seed;
}

function main(): void {
    let motions: ComponentStore<Motion> = new ComponentStore<Motion>(MaxEntities);
    let health: ComponentStore<number> = new ComponentStore<number>(MaxEntities);
    let freeIds: Int32Array = new Int32Array(MaxEntities);
    let freeCount: number = 0;
    for (let e: number = ((MaxEntities - 1) | 0); (e >= 0); (e = ((e - 1) | 0))) {
        (freeIds[(freeCount++)] = e);
    }
    let doomed: Int32Array = new Int32Array(MaxEntities);
    let spawned: bigint = BigInt(0);
    let killed: bigint = BigInt(0);
    let bounces: bigint = BigInt(0);
    for (let tick: number = 0; (tick < Ticks); (tick = ((tick + 1) | 0))) {
        for (let s: number = 0; ((s < SpawnsPerTick) && (freeCount > 0)); (s = ((s + 1) | 0))) {
            let e: number = freeIds[(freeCount = ((freeCount - 1) | 0))];
            let m: { value: Motion } = motions.Add(e);
            (m.value.X = ((((NextRandom() % World) >>> 0)) | 0));
            (m.value.Y = ((((NextRandom() % World) >>> 0)) | 0));
            (m.value.Vx = ((((((NextRandom() % 2001) >>> 0)) | 0) - 1000) | 0));
            (m.value.Vy = ((((((NextRandom() % 2001) >>> 0)) | 0) - 1000) | 0));
            if ((((NextRandom() % 3) >>> 0) !== 0)) {
                (health.Add(e).value = ((50 + ((((NextRandom() % 200) >>> 0)) | 0)) | 0));
            }
            (spawned = BigInt.asIntN(64, (spawned + 1n)));
        }
        for (let i: number = 0; (i < motions.Count); (i = ((i + 1) | 0))) {
            let m: { value: Motion } = motions.At(i);
            (m.value.X = ((m.value.X + m.value.Vx) | 0));
            (m.value.Y = ((m.value.Y + m.value.Vy) | 0));
            if (((m.value.X < 0) || (m.value.X >= World))) {
                (m.value.Vx = ((-m.value.Vx) | 0));
                (m.value.X = ((m.value.X + (Math.imul(2, m.value.Vx) | 0)) | 0));
                (bounces = BigInt.asIntN(64, (bounces + 1n)));
            }
            if (((m.value.Y < 0) || (m.value.Y >= World))) {
                (m.value.Vy = ((-m.value.Vy) | 0));
                (m.value.Y = ((m.value.Y + (Math.imul(2, m.value.Vy) | 0)) | 0));
                (bounces = BigInt.asIntN(64, (bounces + 1n)));
            }
        }
        let doomedCount: number = 0;
        for (let h: number = 0; (h < health.Count); (h = ((h + 1) | 0))) {
            let e: number = health.EntityAt(h);
            let m: { value: Motion } = motions.Get(e);
            if (((m.value.X < Hazard) || (m.value.Y < Hazard))) {
                let hp: { value: number } = health.At(h);
                (hp.value = ((hp.value - 7) | 0));
                if ((hp.value <= 0)) {
                    (doomed[(doomedCount++)] = e);
                }
            }
        }
        for (let c: number = 0; ((c < CullsPerTick) && (motions.Count > 0)); (c = ((c + 1) | 0))) {
            let e: number = motions.EntityAt(((((NextRandom() % (motions.Count >>> 0)) >>> 0)) | 0));
            if (((!health.Contains(e)) || (health.Get(e).value > 0))) {
                if (health.Contains(e)) {
                    (health.Get(e).value = 0);
                }
                (doomed[(doomedCount++)] = e);
            }
        }
        for (let d: number = 0; (d < doomedCount); (d = ((d + 1) | 0))) {
            let e: number = doomed[d];
            if ((!motions.Contains(e))) {
                continue;
            }
            motions.Remove(e);
            if (health.Contains(e)) {
                health.Remove(e);
            }
            (freeIds[(freeCount++)] = e);
            (killed = BigInt.asIntN(64, (killed + 1n)));
        }
    }
    let sx: bigint = BigInt(0);
    let sy: bigint = BigInt(0);
    let hpTotal: bigint = BigInt(0);
    for (let i: number = 0; (i < motions.Count); (i = ((i + 1) | 0))) {
        (sx = BigInt.asIntN(64, (sx + BigInt(motions.At(i).value.X))));
        (sy = BigInt.asIntN(64, (sy + BigInt(motions.At(i).value.Y))));
    }
    for (let h: number = 0; (h < health.Count); (h = ((h + 1) | 0))) {
        (hpTotal = BigInt.asIntN(64, (hpTotal + BigInt(health.At(h).value))));
    }
    console.log(String(spawned));
    console.log(String(killed));
    console.log(String(bounces));
    console.log(String(motions.Count));
    console.log(String(health.Count));
    console.log(String(sx));
    console.log(String(sy));
    console.log(String(hpTotal));
    return;
}

main();
