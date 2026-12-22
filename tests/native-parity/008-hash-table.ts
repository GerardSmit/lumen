const capacity = 1 << 20;
const inserts = 600000;

function hash32(x: number): number {
    let h = 2166136261;
    for (let i = 0; i < 4; i++) {
        h ^= (x >>> (i * 8)) & 0xFF;
        h = Math.imul(h, 16777619);
    }
    return h >>> 0;
}

function put(keys: Uint32Array, values: Int32Array, key: number, value: number): boolean {
    let added = false;
    let slot = hash32(key) & (capacity - 1);
    while (keys[slot] !== 0 && keys[slot] !== key) slot = (slot + 1) & (capacity - 1);
    if (keys[slot] === 0) {
        keys[slot] = key;
        added = true;
    }
    values[slot] += value;
    return added;
}

function get(keys: Uint32Array, values: Int32Array, key: number): number {
    let slot = hash32(key) & (capacity - 1);
    while (keys[slot] !== 0) {
        if (keys[slot] === key) return values[slot];
        slot = (slot + 1) & (capacity - 1);
    }
    return -1;
}

function main(): void {
    const keys = new Uint32Array(capacity);
    const values = new Int32Array(capacity);
    let size = 0;
    let seed = 1;
    for (let i = 0; i < inserts; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        if (put(keys, values, (seed >>> 12) | 1, i & 7)) size++;
    }
    let found = 0;
    let missing = 0;
    for (let key = 1; key < 2000000; key += 2) {
        const value = get(keys, values, key);
        if (value < 0) missing++;
        else found += value;
    }
    console.log(size);
    console.log(found);
    console.log(missing);
}

main();
