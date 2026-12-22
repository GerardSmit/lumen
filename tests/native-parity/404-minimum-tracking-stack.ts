import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let values: ([number, number])[] = [];
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        if ((((((data[i] & 3) | 0)) === 0) && (values.length > 1))) {
            values.pop()!;
        }
        else {
            let sample: number = data[i];
            let prior: [number, number] = new ValueTuple();
            let minimum: number = (_dotnetCollections.tryTake(values, { get value(): [number, number] { return prior; }, set value(_reference1Value: [number, number]) { prior = _reference1Value; } }, new ValueTuple(), false, false) ? (Math.min(sample, prior.Minimum) | 0) : sample);
            values.push(([sample, minimum]).cloneValue());
        }
        let head: [number, number] = (values[values.length - 1]).cloneValue();
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((head.Value + (Math.imul(31, head.Minimum) | 0)) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 290476;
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
