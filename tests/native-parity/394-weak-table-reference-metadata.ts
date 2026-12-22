import * as _dotnetCollections from "./support/collections.ts";

class Resource {
    Kind: number;

    constructor(Kind: number) {
        this.Kind = Kind;
    }

    equals(other: Resource): boolean { return this.Kind === other.Kind; }
}

class Stats {
    constructor(kind: number) {
        (this.Accesses = kind);
    }

    Accesses: number = 0;
}

function Run(data: Int32Array): bigint {
    let metadata: _dotnetCollections.WeakTable<Resource, Stats> = new _dotnetCollections.WeakTable<Resource, Stats>();
    let objects: (Resource)[] = new Array<Resource>(32).fill(null!);
    for (let i: number = 0; (i < objects.length); (i = ((i + 1) | 0))) {
        (objects[i] = new Resource(((i & 7) | 0)));
    }
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let id: number = ((data[i] & 31) | 0);
        if (((((data[i] & 96) | 0)) === 96)) {
            (objects[id] = new Resource(((id & 7) | 0)));
        }
        let resource: Resource = objects[id];
        let stats: Stats = metadata.GetValue(resource, (item: Resource) => (new Stats(item.Kind)));
        (stats.Accesses = ((stats.Accesses + ((1 + (((data[i] >> 5) | 0))) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), stats.Accesses) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 283286;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
