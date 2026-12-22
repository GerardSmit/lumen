const SlotCount: number = 256;

const SlotMask: number = ((SlotCount - 1) | 0);

class Resource {
    Generation: number = 0;

    Weight: number = 0;

    cloneValue(): Resource { return Object.assign(Object.create(Resource.prototype) as Resource, { Generation: this.Generation, Weight: this.Weight }); }
}

type ReadResource = (handle: number, weight: { value: number }) => boolean;

class Host {
    resources: (Resource)[] = Array.from({ length: SlotCount }, () => new Resource());

    Create(slot: number, weight: number): number {
        let resource: { value: Resource } = (() => { const _reference1 = this.resources; const _reference1Index = slot; return { get value(): Resource { return _reference1[_reference1Index]; }, set value(_reference1Value: Resource) { _reference1[_reference1Index] = _reference1Value; } }; })();
        (resource.value.Generation = ((resource.value.Generation + 1) >>> 0));
        (resource.value.Weight = weight);
        return (((((resource.value.Generation << 8) >>> 0)) | (slot >>> 0)) >>> 0);
    }

    TryRead(handle: number, weight: { value: number }): boolean {
        let resource: { value: Resource } = (() => { const _reference2 = this.resources; const _reference2Index = ((handle & SlotMask) >>> 0); return { get value(): Resource { return _reference2[_reference2Index]; }, set value(_reference2Value: Resource) { _reference2[_reference2Index] = _reference2Value; } }; })();
        if ((resource.value.Generation !== ((handle >>> 8) >>> 0))) {
            (weight.value = 0);
            return false;
        }
        (weight.value = resource.value.Weight);
        return true;
    }
}

function RunFrames(host: Host, read: ReadResource): bigint {
    let handles: Uint32Array = new Uint32Array(SlotCount);
    for (let slot: number = 0; (slot < SlotCount); (slot = ((slot + 1) | 0))) {
        (handles[slot] = host.Create(slot, (Math.imul(slot, 3) | 0)));
    }
    let state: number = 197;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < 32768); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        let slot: number = (((((((state >>> 16) >>> 0)) & SlotMask) >>> 0)) | 0);
        let stale: number = handles[slot];
        (handles[slot] = host.Create(slot, ((((state >>> 16) >>> 0)) | 0)));
        let current: number = 0;
        if (((!read(handles[slot], { get value(): number { return current; }, set value(_reference3Value: number) { current = _reference3Value; } })) || read(stale, { get value(): number { return _; }, set value(_reference4Value: number) { _ = _reference4Value; } }))) {
            return BigInt(((-1) | 0));
        }
        let neighbor: number = (((((slot + 1) | 0)) & SlotMask) | 0);
        let other: number = 0;
        if ((!read(handles[neighbor], { get value(): number { return other; }, set value(_reference5Value: number) { other = _reference5Value; } }))) {
            return BigInt(((-1) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(current, 3) | 0) + (Math.imul(other, 5) | 0)) | 0)))));
    }
    return checksum;
}

function main(): void {
    let host: Host = new Host();
    let checksum: bigint = RunFrames(host, ((_receiver: Host) => _receiver.TryRead.bind(_receiver))(host));
    if ((checksum < BigInt(0))) {
        throw new Error("Main returned " + 1);
    }
    console.log(String(checksum));
    return;
}

main();
