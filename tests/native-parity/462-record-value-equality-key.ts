const Repetitions: number = 8192;

class Key {
    Tenant: number;

    Region: number;

    Shard: number;

    constructor(Tenant: number = 0, Region: number = 0, Shard: number = 0) {
        this.Tenant = Tenant;
        this.Region = Region;
        this.Shard = Shard;
    }

    equals(other: Key): boolean { return this.Tenant === other.Tenant && this.Region === other.Region && this.Shard === other.Shard; }

    cloneValue(): Key { return Object.assign(Object.create(Key.prototype) as Key, { Tenant: this.Tenant, Region: this.Region, Shard: this.Shard }); }
}

function Run(a: number, b: number): bigint {
    let source: Key = new Key((((((a >>> 24) >>> 0)) & 7) >>> 0), (((((a >>> 16) >>> 0)) & 7) >>> 0), (((((a >>> 8) >>> 0)) & 7) >>> 0));
    let target: Key = new Key((((((b >>> 24) >>> 0)) & 7) >>> 0), (((((b >>> 16) >>> 0)) & 7) >>> 0), (((((b >>> 8) >>> 0)) & 7) >>> 0));
    return BigInt((((_left: Key | null, _right: Key | null) => _left === _right || (_left !== null && _right !== null && _left.equals(_right)))(source, target) ? (((((a & 255) >>> 0)) + 1) >>> 0) : 0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
