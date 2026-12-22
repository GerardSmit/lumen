import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let retries: (([number, number])[])[] = new Array<([number, number])[]>(32).fill(null!);
    for (let bucket: number = 0; (bucket < retries.length); (bucket = ((bucket + 1) | 0))) {
        (retries[bucket] = []);
    }
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < ((data.length + 32) | 0)); (tick = ((tick + 1) | 0))) {
        let due: ([number, number])[] = retries[((tick & 31) | 0)];
        if ((tick < data.length)) {
            due.push(([tick, 0]).cloneValue());
        }
        let retry: [number, number] = new ValueTuple();
        while (_dotnetCollections.tryTake(due, { get value(): [number, number] { return retry; }, set value(_reference1Value: [number, number]) { retry = _reference1Value; } }, new ValueTuple(), true, true)) {
            let failBefore: number = ((data[retry.Job] & 3) | 0);
            if ((retry.Attempt === failBefore)) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((retry.Job + 1) | 0)), (((tick + 1) | 0))) | 0)))));
            }
            else {
                retries[(((((tick + (((1 << retry.Attempt) | 0))) | 0)) & 31) | 0)].push(([retry.Job, ((retry.Attempt + 1) | 0)]).cloneValue());
            }
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 258121;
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
