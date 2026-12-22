import * as _dotnetJson from "./support/json.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

const Scene: string = "{ \u0022entities\u0022 : [\n    { \u0022visible\u0022 : true, \u0022mesh\u0022:\u0022oak-large\u0022, \u0022id\u0022:41, \u0022position\u0022:[12, -9, 4] },\n    {\u0022position\u0022:[-11,6,0],\u0022id\u0022:42,\u0022mesh\u0022:\u0022oak-small\u0022,\u0022visible\u0022:true},\n    {\u0022mesh\u0022:\u0022stone-wall\u0022, \u0022position\u0022 : [8,0,-13], \u0022visible\u0022:false, \u0022id\u0022:43},\n    {\u0022id\u0022:44, \u0022position\u0022:[0,18,6], \u0022mesh\u0022:\u0022snow-drift\u0022, \u0022visible\u0022:true},\n    {\u0022visible\u0022:false,\u0022id\u0022:45,\u0022position\u0022:[14,0,9],\u0022mesh\u0022:\u0022drawbridge\u0022},\n    {\u0022mesh\u0022:\u0022flag-\\u0062lue\u0022,\u0022position\u0022:[-3, 5, 21],\u0022id\u0022:46,\u0022visible\u0022:true}\n] }";

function LoadScene(scene: string, checksum: number): number {
    let document: _dotnetJson.JsonDocument = _dotnetJson.JsonDocument.Parse(scene);
    for (const entity of document.RootElement.GetProperty("entities").EnumerateArray()) {
        let id: number = entity.GetProperty("id").GetInt32();
        let mesh: string = (entity.GetProperty("mesh").GetString())!;
        let position: _dotnetJson.JsonElement = entity.GetProperty("position");
        let visible: boolean = entity.GetProperty("visible").GetBoolean();
        (checksum = Mix(checksum, id));
        (checksum = Mix(checksum, mesh.length));
        for (const character of codeUnits(mesh)) {
            (checksum = Mix(checksum, character));
        }
        for (let axis: number = 0; (axis < 3); (axis = ((axis + 1) | 0))) {
            (checksum = Mix(checksum, position.at(axis).GetInt32()));
        }
        (checksum = Mix(checksum, (visible ? 1 : 0)));
    }
    return checksum;
}

function Mix(checksum: number, value: number): number {
    return (Math.imul((((checksum ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function main(): void {
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < 2048); (i = ((i + 1) | 0))) {
        (checksum = LoadScene(Scene, checksum));
    }
    console.log(String(checksum));
    return;
}

main();
