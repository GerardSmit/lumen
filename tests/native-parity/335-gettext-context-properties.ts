import * as _dotnetCollections from "./support/collections.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let separator: number = text.indexOf(String.fromCharCode(124));
    let key: [string, string] = ([text.slice(0, separator), text.slice((((separator + 1) | 0)))]).cloneValue();
    let value: string = "";
    let translation: string = (_dotnetCollections.tryGet(Catalog, (key).cloneValue(), { get value(): string { return value; }, set value(_reference1Value: string) { value = _reference1Value; } }, "") ? value : key.Item2);
    let hash: number = 0;
    for (const unit of codeUnits(translation)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
    }
    return hash;
}

const Catalog: _dotnetCollections.TupleMap<[string, string], string> = new _dotnetCollections.TupleMap<[string, string], string>([[(["file", "Open"]).cloneValue(), "Datei laden"], [(["menu", "Open"]).cloneValue(), "Oeffnen"], [(["menu", "Exit"]).cloneValue(), "Beenden"], [(["status", "Ready"]).cloneValue(), "Bereit"], [(["file", "Close"]).cloneValue(), "Datei schliessen"]]);

function main(): void {
    let fixtures: (string)[] = ["file|Open", "menu|Open", "menu|Exit", "status|Ready", "unknown|Open", "file|Close"];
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
