import { cycleChecksum } from "./support/inputs.ts";

type Patch = { op: string; path: string; value?: unknown };

function run(text: string): number {
    const settings = new Map<string, number>([["width", 1280], ["scale", 2], ["samples", 4]]);
    for (const patch of JSON.parse(text) as Patch[]) {
        const field = patch.path.slice(1);
        if (patch.path !== "/" + field || !["width", "scale", "samples"].includes(field) || !settings.has(field)) {
            throw new RangeError("Unexpected settings path");
        }
        const fields = Object.keys(patch).length;
        if (patch.op === "remove" && fields === 2) {
            settings.delete(field);
        } else if (patch.op === "replace" && fields === 3 && typeof patch.value === "number" &&
            Number.isInteger(patch.value) && patch.value >= -2147483648 && patch.value <= 2147483647) {
            settings.set(field, patch.value);
        } else throw new RangeError("Unexpected patch operation");
    }
    let hash = 2166136261;
    for (const field of ["width", "scale", "samples"]) {
        const value = settings.get(field);
        hash = Math.imul(hash ^ Number(value !== undefined), 16777619);
        hash = Math.imul(hash ^ (value ?? 0), 16777619);
    }
    return hash >>> 0;
}

const fixtures = [
    '[{"op":"replace","path":"/width","value":1920}]',
    '[ { "path" : "/width", "value" : 1920, "op" : "replace" } ]',
    '[\n{"path":"/scale","op":"remove"}, {"value":720,"op":"replace","path":"/width"}\n]',
    '[{"value":0,"path":"/scale","op":"replace"},{"op":"replace", "value":8,"path":"/samples"}]',
    '[{"\\u0070ath":"\\/samples", "op":"remove"}, {"path": "/width", "op": "remove"}]',
    '[{"op":"replace","path":"/width","value":1680},{"path":"/width", "op":"replace", "value":-1}]',
    " [ ] ",
];

console.log(cycleChecksum(fixtures, 1024, run));
