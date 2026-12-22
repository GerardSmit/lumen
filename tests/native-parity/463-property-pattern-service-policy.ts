const Repetitions: number = 8192;

class Request {
    Size: number;

    Priority: number;

    Trusted: boolean;

    constructor(Size: number = 0, Priority: number = 0, Trusted: boolean = false) {
        this.Size = Size;
        this.Priority = Priority;
        this.Trusted = Trusted;
    }

    equals(other: Request): boolean { return this.Size === other.Size && this.Priority === other.Priority && this.Trusted === other.Trusted; }

    cloneValue(): Request { return Object.assign(Object.create(Request.prototype) as Request, { Size: this.Size, Priority: this.Priority, Trusted: this.Trusted }); }
}

function Run(a: number, b: number): bigint {
    let request: Request = new Request(((((a & 255) >>> 0)) | 0), (((b >>> 20) >>> 0)), ((((b & 8) >>> 0)) !== 0));
    return ((value1: Request) => { if ((value1 != null && (value1.Trusted === true) && (value1.Size < 128))) return BigInt.asUintN(64, (5n * BigInt(request.Priority))); if ((value1 != null && (value1.Size >= 128) && (value1.Priority > 1500))) return BigInt.asUintN(64, (3n * BigInt(request.Priority))); if ((value1 != null && (value1.Size < 32))) return BigInt.asUintN(64, (2n * BigInt(request.Priority))); if (true) return BigInt(1); throw new Error("Switch expression has no matching arm"); })(request);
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
