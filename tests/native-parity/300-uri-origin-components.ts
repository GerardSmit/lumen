import * as _dotnetAddress from "./support/address.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let uri: { Host: string; Port: number } = _dotnetAddress.uriOrigin(text);
    let hash: number = (uri.Port >>> 0);
    for (const unit of codeUnits(uri.Host)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["https://Example.COM/file", "http://localhost:8080/a", "https://foo.io:443/?k=1", "http://user:pass@example.org:82/#anchor", "http://LOCALHOST"];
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
