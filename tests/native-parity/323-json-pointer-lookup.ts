import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

import * as _dotnetJson from "./support/json.ts";

function Run(text: string): number {
    let document: _dotnetJson.JsonDocument = _dotnetJson.JsonDocument.Parse(Fixture);
    let current: _dotnetJson.JsonElement = document.RootElement;
    for (const segment of _dotnetText.split(text.slice(1), 47, 0)) {
        let key: string = segment.replaceAll("~1", () => "/").replaceAll("~0", () => "~");
        if ((current.ValueKind === 2)) {
            let index: number = 0;
            if (((!_dotnetParsing.tryParseInt(key, { get value(): number { return index; }, set value(_reference1Value: number) { index = _reference1Value; } }, true)) || ((index >>> 0) >= (current.GetArrayLength() >>> 0)))) {
                return 0;
            }
            (current = current.at(index));
        }
        else {
            if ((!current.TryGetProperty(key, { get value(): _dotnetJson.JsonElement { return current; }, set value(_reference2Value: _dotnetJson.JsonElement) { current = _reference2Value; } }))) {
                return 0;
            }
        }
    }
    let value: number = 0;
    return (current.TryGetUInt32({ get value(): number { return value; }, set value(_reference3Value: number) { value = _reference3Value; } }) ? value : 0);
}

const Fixture: string = "{\u0022render\u0022:{\u0022size\u0022:{\u0022width\u0022:1920,\u0022height\u0022:1080}},\u0022nodes\u0022:[{\u0022id\u0022:7},{\u0022id\u0022:18}],\u0022escaped\u0022:{\u0022~name\u0022:31,\u0022a/b\u0022:32}}";

function main(): void {
    let fixtures: (string)[] = ["/render/size/width", "/nodes/0/id", "/nodes/1/id", "/render/size/height", "/render/unknown", "/escaped/~0name", "/escaped/a~1b", "/nodes/2/id"];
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
