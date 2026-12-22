const Repetitions: number = 8192;

class PacketLimits {
    Header: number;

    Body: number;

    Padding: number;

    UnitPrice: number;

    constructor(Header: number = 0, Body: number = 0, Padding: number = 0, UnitPrice: number = 0) {
        this.Header = Header;
        this.Body = Body;
        this.Padding = Padding;
        this.UnitPrice = UnitPrice;
    }

    equals(other: PacketLimits): boolean { return this.Header === other.Header && this.Body === other.Body && this.Padding === other.Padding && this.UnitPrice === other.UnitPrice; }

    cloneValue(): PacketLimits { return Object.assign(Object.create(PacketLimits.prototype) as PacketLimits, { Header: this.Header, Body: this.Body, Padding: this.Padding, UnitPrice: this.UnitPrice }); }
}

function Cost(limits: { value: PacketLimits }): bigint {
    return BigInt.asUintN(64, (BigInt((BigInt((((((Math.imul(2, limits.value.Header) >>> 0) + (Math.imul(3, limits.value.Body) >>> 0)) >>> 0) + limits.value.Padding) >>> 0)))) * BigInt.asUintN(64, BigInt(limits.value.UnitPrice))));
}

function Run(a: number, b: number): bigint {
    let limits: PacketLimits = new PacketLimits(((a & 65535) >>> 0), ((b & 65535) >>> 0), ((a >>> 16) >>> 0), ((b >>> 16) >>> 0));
    return Cost({ get value(): PacketLimits { return limits; }, set value(_reference1Value: PacketLimits) { limits = _reference1Value; } });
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
        let a: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference3Value: number) { state = _reference3Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
