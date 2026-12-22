import * as _dotnetCollections from "./support/collections.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let advance: number = 0;
    let previous: number = 0;
    for (const character of codeUnits(text)) {
        (advance = ((advance + ((character === 32) ? 4 : 9)) | 0));
        let delta: number = 0;
        if (_dotnetCollections.tryGet(Kerning, ([previous, character]).cloneValue(), { get value(): number { return delta; }, set value(_reference1Value: number) { delta = _reference1Value; } }, 0)) {
            (advance = ((advance + delta) | 0));
        }
        (previous = character);
    }
    return (advance >>> 0);
}

const Kerning: _dotnetCollections.TupleMap<[number, number], number> = new _dotnetCollections.TupleMap<[number, number], number>([[([65, 86]).cloneValue(), ((-2) | 0)], [([84, 111]).cloneValue(), ((-2) | 0)], [([86, 65]).cloneValue(), ((-1) | 0)], [([87, 97]).cloneValue(), ((-1) | 0)]]);

function main(): void {
    let fixtures: (string)[] = ["AVAV", "AVA To", "ToTo", "Wave", "V T A", ""];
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
