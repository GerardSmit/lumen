import * as _dotnetText from "./support/text.ts";

import * as _dotnetCollections from "./support/collections.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let fields: Map<string, string> = new Map<string, string>();
    for (const token of _dotnetText.split(text, 32, 1)) {
        let parts: (string)[] = _dotnetText.split(token, 61, 0, 2);
        fields.set(parts[0], parts[1]);
    }
    let status: string = "";
    let width: string = "";
    return (((_dotnetCollections.tryGet(fields, "status", { get value(): string { return status; }, set value(_reference1Value: string) { status = _reference1Value; } }, "") && (status === "ok")) && _dotnetCollections.tryGet(fields, "dur", { get value(): string { return width; }, set value(_reference2Value: string) { width = _reference2Value; } }, "")) ? _dotnetParsing.parseInt32(width, false) : 0);
}

function main(): void {
    let fixtures: (string)[] = ["event=frame dur=17 status=ok", "event=frame dur=25 status=skip", "status=ok event=asset dur=41", "dur=0 status=ok", "status=failed dur=6", ""];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 1024); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: string = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
