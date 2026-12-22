import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let fields: (string)[] = _dotnetText.split(input, 64, 0, 2);
    let name: string = fields[0];
    let slash: number = name.indexOf(String.fromCharCode(47));
    let prefix: string = ((slash >= 0) ? name.slice(0, slash) : "");
    let explicitRegistry: boolean = ((prefix.includes(String.fromCharCode(46)) || prefix.includes(String.fromCharCode(58))) || (prefix === "localhost"));
    let registry: string = (explicitRegistry ? prefix : "docker.io");
    let path: string = (explicitRegistry ? name.slice((((slash + 1) | 0))) : name);
    let finalSlash: number = path.lastIndexOf(String.fromCharCode(47));
    let colon: number = path.lastIndexOf(String.fromCharCode(58));
    let tag: string = ((colon > finalSlash) ? path.slice((((colon + 1) | 0))) : "-");
    if ((colon > finalSlash)) {
        (path = path.slice(0, colon));
    }
    return ("" + registry + "|" + path + "|" + tag + "|" + (((fields.length === 2) ? fields[1] : "-")));
}

const Examples: ([string, string])[] = [["acme/web:1", "docker.io|acme/web|1|-"], ["d.example:5000/dir/image:local@sha256:1234", "d.example:5000|dir/image|local|sha256:1234"], ["localhost/test", "localhost|test|-|-"], ["tiny@sha256:dead", "docker.io|tiny|-|sha256:dead"], ["bare:latest", "docker.io|bare|latest|-"], ["registry:5000/root", "registry:5000|root|-|-"]];

function Run(): number {
    let hash: number = 2166136261;
    for (const [input, expected] of Examples) {
        let result: string = Project(input);
        if ((!(result === expected))) {
            throw new Error(("" + "For \u0027" + input + "\u0027 got \u0027" + result + "\u0027, expected \u0027" + expected + "\u0027."));
        }
        for (const value of new TextEncoder().encode(result)) {
            (hash = (Math.imul((((hash ^ value) >>> 0)), 16777619) >>> 0));
        }
        (hash = (Math.imul((((hash ^ 255) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let checksum: bigint = BigInt(0);
    for (let repeat: number = 0; (repeat < 256); (repeat = ((repeat + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run()))));
    }
    console.log(String(checksum));
    return;
}

main();
