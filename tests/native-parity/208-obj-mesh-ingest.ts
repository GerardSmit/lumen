import * as _dotnetText from "./support/text.ts";

import * as _dotnetMemory from "./support/memory.ts";

import * as _dotnetParsing from "./support/parsing.ts";

const Mesh: string = "# Low-poly prism\no Crate\nv -1.5 -0.5 0.0\nv 1.5 -0.5 0.0\nv 1.5 0.5 0.0\nv -1.5 0.5 0.0\nv -1.5 -0.5 2.5\nv 1.5 -0.5 2.5\nv 1.5 0.5 2.5\nv -1.5 0.5 2.5\nf 1 4 3\nf 1 3 2\nf 5 6 7\nf 5 7 8\nf 1 2 6\nf 1 6 5\nf 3 4 8\nf 3 8 7";

function LoadMesh(mesh: string, checksum: number): number {
    let reader: _dotnetMemory.StringReader = new _dotnetMemory.StringReader(mesh);
    let line: string = "";
    while ((((line = reader.ReadLine())) !== null)) {
        if ((((line.length < 2) || (line.charCodeAt(1) !== 32)) || (((line.charCodeAt(0) !== 118) && (line.charCodeAt(0) !== 102))))) {
            continue;
        }
        let fields: (string)[] = _dotnetText.split(line, 32, 1);
        for (let i: number = 1; (i < fields.length); (i = ((i + 1) | 0))) {
            let value: number = ((line.charCodeAt(0) === 118) ? ((Math.fround((Math.fround(Number(fields[i])) * Math.fround(2)))) | 0) : ((_dotnetParsing.parseInt32(fields[i], true) - 1) | 0));
            (checksum = (Math.imul((((checksum ^ (value >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    return checksum;
}

function main(): void {
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < 2048); (i = ((i + 1) | 0))) {
        (checksum = LoadMesh(Mesh, checksum));
    }
    console.log(String(checksum));
    return;
}

main();
