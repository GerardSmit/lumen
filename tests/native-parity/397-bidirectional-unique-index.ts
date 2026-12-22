import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let forward: Map<number, number> = new Map<number, number>();
    let reverse: Map<number, number> = new Map<number, number>();
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let item: number = ((data[i] & 63) | 0);
        let slot: number = ((data[(((((i + 261) | 0)) & 1023) | 0)] & 31) | 0);
        let formerSlot: number = 0;
        if (_dotnetCollections.tryGet(forward, item, { get value(): number { return formerSlot; }, set value(_reference1Value: number) { formerSlot = _reference1Value; } }, 0, true)) {
            reverse.delete(formerSlot);
        }
        let displaced: number = 0;
        if (_dotnetCollections.tryGet(reverse, slot, { get value(): number { return displaced; }, set value(_reference2Value: number) { displaced = _reference2Value; } }, 0)) {
            forward.delete(displaced);
        }
        forward.set(item, slot);
        reverse.set(slot, item);
        let itemProbe: number = ((data[(((((i + 503) | 0)) & 1023) | 0)] & 63) | 0);
        let slotProbe: number = ((data[(((((i + 711) | 0)) & 1023) | 0)] & 31) | 0);
        let foundSlot: number = 0;
        let mappedSlot: number = (_dotnetCollections.tryGet(forward, itemProbe, { get value(): number { return foundSlot; }, set value(_reference3Value: number) { foundSlot = _reference3Value; } }, 0) ? ((foundSlot + 1) | 0) : 0);
        let foundItem: number = 0;
        let mappedItem: number = (_dotnetCollections.tryGet(reverse, slotProbe, { get value(): number { return foundItem; }, set value(_reference4Value: number) { foundItem = _reference4Value; } }, 0) ? ((foundItem + 1) | 0) : 0);
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((((((forward.size + (Math.imul(13, slot) | 0)) | 0) + (Math.imul(17, mappedSlot) | 0)) | 0) + (Math.imul(37, mappedItem) | 0)) | 0))) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 285443;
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
