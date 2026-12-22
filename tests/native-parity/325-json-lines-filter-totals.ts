import * as _dotnetText from "./support/text.ts";

import * as _dotnetJson from "./support/json.ts";

function trimNet(text: string): string {
    let start = 0;
    let end = text.length;
    const space = (c: number): boolean =>
        (c >= 9 && c <= 13) || c === 32 || c === 133 || c === 160 || c === 5760 ||
        (c >= 8192 && c <= 8202) || c === 8232 || c === 8233 || c === 8239 ||
        c === 8287 || c === 12288;
    while (start < end && space(text.charCodeAt(start))) start++;
    while (end > start && space(text.charCodeAt(end - 1))) end--;
    return text.slice(start, end);
}

function Run(text: string): number {
    let sum: number = 0;
    for (const line of _dotnetText.lines(text.slice())) {
        if ((trimNet(line).length === 0)) {
            continue;
        }
        let document: _dotnetJson.JsonDocument = _dotnetJson.JsonDocument.Parse(line);
        let record: _dotnetJson.JsonElement = document.RootElement;
        let state: _dotnetJson.JsonElement = new _dotnetJson.JsonElement();
        let bytes: _dotnetJson.JsonElement = new _dotnetJson.JsonElement();
        let count: number = 0;
        if ((((((record.TryGetProperty("state", { get value(): _dotnetJson.JsonElement { return state; }, set value(_reference1Value: _dotnetJson.JsonElement) { state = _reference1Value; } }) && (state.ValueKind === 3)) && state.ValueEquals("done")) && record.TryGetProperty("bytes", { get value(): _dotnetJson.JsonElement { return bytes; }, set value(_reference2Value: _dotnetJson.JsonElement) { bytes = _reference2Value; } })) && (bytes.ValueKind === 4)) && bytes.TryGetUInt32({ get value(): number { return count; }, set value(_reference3Value: number) { count = _reference3Value; } }))) {
            (sum = ((sum + count) >>> 0));
        }
    }
    return sum;
}

function main(): void {
    let fixtures: (string)[] = ["{\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:15}\n{\u0022state\u0022:\u0022queued\u0022,\u0022bytes\u0022:600}\n{\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:23}", "  { \u0022bytes\u0022 : 62, \u0022state\u0022 : \u0022done\u0022, \u0022label\u0022 : \u0022asset \\\u0022a\\\u0022\u0022 }\r\n{\u0022bytes\u0022:7,\u0022state\u0022:\u0022done\u0022}", " \t\r\n", "{\u0022meta\u0022:{\u0022bytes\u0022:800,\u0022state\u0022:\u0022done\u0022},\u0022state\u0022:\u0022retry\u0022,\u0022bytes\u0022:994}", "{\u0022state\u0022:\u0022do\\u006ee\u0022,\u0022b\\u0079tes\u0022:31,\u0022tags\u0022:[\u0022warm\u0022,{\u0022state\u0022:\u0022queued\u0022}]}\n{\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:70}", "{\u0022state\u0022:\u0022done\u0022,\u0022state\u0022:\u0022queued\u0022,\u0022bytes\u0022:50}\n{\u0022state\u0022:\u0022queued\u0022,\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:32}", "{\u0022state\u0022:\u0022done\u0022}\n{\u0022bytes\u0022:55}\n{\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:12.5}\n{\u0022state\u0022:true,\u0022bytes\u0022:72}\n{\u0022state\u0022:\u0022done\u0022,\u0022bytes\u0022:4294967296}"];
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
