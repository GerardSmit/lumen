import { sumPairs } from "./support/inputs.ts";

type Resource = Readonly<{ id: number; version: number; bytes: number; access: number }>;
type Slot<T> = { value: T };

const labels = ["normal", "shadow", "detail", "terrain", "mask", "depth", "cube", "color"];

function swap<T>(first: Slot<T>, second: Slot<T>): void {
    const saved = first.value;
    first.value = second.value;
    second.value = saved;
}

function mix(hash: number, value: number): number { return Math.imul(hash ^ value, 16777619) >>> 0; }

function observe(hash: number, resource: Resource, label: string): number {
    hash = mix(hash, resource.id);
    hash = mix(hash, resource.version);
    hash = mix(hash, resource.bytes);
    hash = mix(hash, resource.access);
    for (let i = 0; i < label.length; i++) hash = mix(hash, label.charCodeAt(i));
    return mix(hash, label.length);
}

function describe(value: number): Resource {
    return { id: value & 255, version: value >>> 16, bytes: (value >>> 8) & 65535, access: value >>> 24 };
}

function run(a: number, b: number): bigint {
    const active: Slot<Resource> = { value: describe(a) };
    const staged: Slot<Resource> = { value: describe(b) };
    const activeLabel = { value: labels[(a >>> 5) & 7] };
    const stagedLabel = { value: labels[(b >>> 5) & 7] };
    if ((a & 1) !== 0) {
        swap(active, staged);
        swap(activeLabel, stagedLabel);
    }
    active.value = { ...active.value, version: active.value.version + 1 };
    const hash = observe(2166136261, active.value, activeLabel.value);
    return BigInt(observe(hash, staged.value, stagedLabel.value));
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
