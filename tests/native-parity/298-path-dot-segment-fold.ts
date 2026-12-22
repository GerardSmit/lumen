import * as _dotnetText from "./support/text.ts";

import * as _dotnetCollections from "./support/collections.ts";

function Run(text: string): number {
    let components: (string)[] = [];
    for (const component of _dotnetText.split(text, 47, 1)) {
        if ((component === ".")) {
            continue;
        }
        if ((component === "..")) {
            _dotnetCollections.tryTake(components, { get value(): string { return _; }, set value(_reference1Value: string) { _ = _reference1Value; } }, "", false, true);
        }
        else {
            components.push(component);
        }
    }
    let hash: number = 0;
    for (const part of components) {
        (hash = (((Math.imul(hash, 31) >>> 0) + (part.length >>> 0)) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["a/./b/../c", "../../foo", "dir///sub/x", "folder/last/..", "/a/../../b", "."];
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
