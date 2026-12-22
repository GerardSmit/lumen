import * as binary from "./support/binary.ts";

import * as _dotnetAddress from "./support/address.ts";

function Run(text: string): number {
    let bytes: Uint8Array = _dotnetAddress.ipBytes(text).slice();
    let hash: number = 0;
    for (let i: number = 0; (i < bytes.length); (i = ((i + 2) | 0))) {
        (hash = (((Math.imul(hash, 37) >>> 0) + binary.view(bytes.subarray(i)).getUint16(0, false)) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["::", "::1", "2001:db8::8:800:200c:417a", "fe80::a", "1:2:3:4:5:6:7:8", "a:b::c:d"];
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
