const DataLength: number = 4127;

const Repetitions: number = 96;

function Run(data: Uint8Array, start: number): bigint {
    let result: number = 2166136261;
    let copy: Uint8Array = data.subarray(start).slice();
    let oldSize: number = copy.length;
    ((_array: { value: Uint8Array }, _length: number) => { const resized = new Uint8Array(_length); resized.set(_array.value.subarray(0, _length)); _array.value = resized; })({ get value(): Uint8Array { return copy; }, set value(_reference1Value: Uint8Array) { copy = _reference1Value; } }, ((oldSize + 41) | 0));
    (copy[copy.length - 1] = 9);
    for (let i: number = 0; (i < copy.length); (i = ((i + 1) | 0))) {
        (result = (Math.imul((((result ^ copy[i]) >>> 0)), 16777619) >>> 0));
    }
    return BigInt(result);
}

function main(): void {
    let data: Uint8Array = new Uint8Array(DataLength);
    let state: number = 2060018641;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) & 255));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + Run(data, ((rep & 31) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
