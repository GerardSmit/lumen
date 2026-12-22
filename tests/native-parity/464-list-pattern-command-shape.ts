const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    let command: Uint8Array = new Uint8Array([((((a & 7) >>> 0)) & 255), ((((a >>> 8) >>> 0)) & 255), ((((a >>> 16) >>> 0)) & 255), (b & 255), ((((b & 3) >>> 0)) & 255)]);
    let index!: number;
    let value!: number;
    let count!: number;
    return ((value1: Uint8Array) => { if ((value1 != null && value1.length >= 3 && (value1[0] === 0) && ((index = value1[1]), true) && (value1[value1.length - 1] === 1))) return BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(index)) + BigInt(1))); if ((value1 != null && value1.length === 5 && (value1[0] === 1) && true && ((value = value1[2]), true) && true && (value1[4] === 0))) return BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(value)) * BigInt(2))); if ((value1 != null && value1.length >= 3 && (value1[0] === 2) && ((count = value1[value1.length - 2]), true) && (value1[value1.length - 1] === 3))) return BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(count)) * BigInt(3))); if (true) return BigInt(0); throw new Error("Switch expression has no matching arm"); })(command);
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    if (((((Run(768, 1) !== BigInt(4)) || (Run(1179649, 0) !== BigInt(36))) || (Run(2, 7) !== BigInt(21))) || (Run(3, 0) !== BigInt(0)))) {
        throw new Error("Main returned " + 1);
    }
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
