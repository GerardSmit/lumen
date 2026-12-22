import * as _dotnetText from "./support/text.ts";

import * as _dotnetCollections from "./support/collections.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let request: (string)[] = _dotnetText.split(text, 58, 0);
    let frames: Int32Array = null!;
    if ((!_dotnetCollections.tryGet(Clips, request[0], { get value(): Int32Array { return frames; }, set value(_reference1Value: Int32Array) { frames = _reference1Value; } }, null!))) {
        return 0;
    }
    let tick: number = _dotnetParsing.parseInt32(request[1], true);
    let index: number = ((((tick / 2) | 0) % frames.length) | 0);
    return (frames[index] >>> 0);
}

const Clips: Map<string, Int32Array> = new Map<string, Int32Array>([["idle", new Int32Array([7, 8, 9])], ["run", new Int32Array([11, 12, 14, 17])], ["jump", new Int32Array([20, 23, 24, 28, 29])]]);

function main(): void {
    let fixtures: (string)[] = ["idle:0", "run:8", "run:3", "jump:5", "idle:6", "missing:8"];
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
