const Elements: number = 1000000;

const Unions: number = 900000;

const Queries: number = 2000000;

let seed: bigint = 1234567n;

function NextRandom(): number {
    (seed = BigInt.asUintN(64, (BigInt.asUintN(64, (seed * 6364136223846793005n)) + 1442695040888963407n)));
    return (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (seed >> BigInt(33 & 63)))))) >>> 0);
}

function Find(parent: Int32Array, x: number): number {
    while ((parent[x] !== x)) {
        (parent[x] = parent[parent[x]]);
        (x = parent[x]);
    }
    return x;
}

function Union(parent: Int32Array, size: Int32Array, a: number, b: number): boolean {
    (a = Find(parent, a));
    (b = Find(parent, b));
    if ((a === b)) {
        return false;
    }
    if ((size[a] < size[b])) {
        ([a, b] = ([b, a]).cloneValue());
    }
    (parent[b] = a);
    (size[a] = ((size[a] + size[b]) | 0));
    return true;
}

function main(): void {
    let parent: Int32Array = new Int32Array(Elements);
    let size: Int32Array = new Int32Array(Elements);
    for (let i: number = 0; (i < Elements); (i = ((i + 1) | 0))) {
        (parent[i] = i);
        (size[i] = 1);
    }
    let components: number = Elements;
    let mergesAtHalf: number = 0;
    for (let u: number = 0; (u < Unions); (u = ((u + 1) | 0))) {
        let a: number = ((((NextRandom() % Elements) >>> 0)) | 0);
        let b: number = ((((NextRandom() % Elements) >>> 0)) | 0);
        if (Union(parent, size, a, b)) {
            (components = ((components - 1) | 0));
        }
        if ((u === ((Unions / 2) | 0))) {
            (mergesAtHalf = ((Elements - components) | 0));
        }
    }
    let connected: number = 0;
    for (let q: number = 0; (q < Queries); (q = ((q + 1) | 0))) {
        let a: number = ((((NextRandom() % Elements) >>> 0)) | 0);
        let b: number = ((((NextRandom() % Elements) >>> 0)) | 0);
        if ((Find(parent, a) === Find(parent, b))) {
            (connected = ((connected + 1) | 0));
        }
    }
    let largest: number = 0;
    let rootsSum: bigint = BigInt(0);
    for (let i: number = 0; (i < Elements); (i = ((i + 1) | 0))) {
        if ((parent[i] === i)) {
            (rootsSum = BigInt.asIntN(64, (rootsSum + BigInt(i))));
            (largest = (Math.max(largest, size[i]) | 0));
        }
    }
    console.log(String(components));
    console.log(String(mergesAtHalf));
    console.log(String(connected));
    console.log(String(largest));
    console.log(String(rootsSum));
    return;
}

main();
