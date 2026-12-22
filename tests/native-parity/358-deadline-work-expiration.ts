import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let deadlines: _dotnetCollections.PriorityQueue<number, number> = new _dotnetCollections.PriorityQueue<number, number>();
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < ((data.length + 32) | 0)); (tick = ((tick + 1) | 0))) {
        if ((tick < data.length)) {
            deadlines.Enqueue(tick, ((((((((((tick + 1) | 0) + (((data[tick] & 15) | 0))) | 0)) << 10) | 0)) | tick) | 0));
        }
        let job: number = 0;
        let deadline: number = 0;
        while ((deadlines.TryPeek({ get value(): number { return job; }, set value(_reference1Value: number) { job = _reference1Value; } }, { get value(): number { return deadline; }, set value(_reference2Value: number) { deadline = _reference2Value; } }, 0, 0) && ((((deadline >> 10) | 0)) < tick))) {
            deadlines.Dequeue();
            (checksum = BigInt.asIntN(64, (checksum - BigInt(((job + 1) | 0)))));
        }
        let served: number = 0;
        if ((((((tick & 3) | 0)) === 0) && deadlines.TryDequeue({ get value(): number { return served; }, set value(_reference3Value: number) { served = _reference3Value; } }, { get value(): number { return _; }, set value(_reference4Value: number) { _ = _reference4Value; } }, 0, 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((served + 1) | 0)), (((tick + 1) | 0))) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 257402;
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
