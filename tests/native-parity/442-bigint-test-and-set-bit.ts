const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    let bitmap: bigint = (BigInt(a) | ((BigInt(b) << BigInt(64))));
    let bit: number = ((((b % 96) >>> 0)) | 0);
    let flag: bigint = (1n << BigInt(bit));
    let present: boolean = (((bitmap & flag)) !== BigInt(0));
    (bitmap = (bitmap | flag));
    let updated: bigint = BigInt((Number(BigInt.asUintN(32, ((((bitmap >> BigInt(bit))) & BigInt(1))))) >>> 0));
    let left: bigint = BigInt((Number(BigInt.asUintN(32, ((((bitmap >> BigInt(((((((bit + 95) | 0)) % 96) | 0))))) & BigInt(1))))) >>> 0));
    let right: bigint = BigInt((Number(BigInt.asUintN(32, ((((bitmap >> BigInt(((((((bit + 1) | 0)) % 96) | 0))))) & BigInt(1))))) >>> 0));
    let low: bigint = BigInt((Number(BigInt.asUintN(32, ((bitmap & BigInt(4294967295))))) >>> 0));
    let middle: bigint = BigInt((Number(BigInt.asUintN(32, ((((bitmap >> BigInt(32))) & BigInt(4294967295))))) >>> 0));
    let high: bigint = BigInt((Number(BigInt.asUintN(32, ((bitmap >> BigInt(64))))) >>> 0));
    return BigInt.asUintN(64, (BigInt.asUintN(64, (BigInt.asUintN(64, (BigInt.asUintN(64, (BigInt.asUintN(64, (BigInt.asUintN(64, (low + BigInt.asUintN(64, (BigInt(3) * middle)))) + BigInt.asUintN(64, (BigInt(5) * high)))) + BigInt.asUintN(64, (BigInt(7) * updated)))) + BigInt.asUintN(64, (BigInt(11) * left)))) + BigInt.asUintN(64, (BigInt(13) * right)))) + ((present ? BigInt.asUintN(64, (BigInt.asUintN(64, BigInt(bit)) + BigInt(1))) : BigInt(0)))));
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
