import * as binary from "./support/binary.ts";

import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

import * as _dotnetAddress from "./support/address.ts";

function Run(text: string): number {
    let fields: (string)[] = _dotnetText.split(text, 32, 0);
    let cidr: (string)[] = _dotnetText.split(fields[0], 47, 0);
    let network: number = binary.view(_dotnetAddress.ipBytes(cidr[0]).slice()).getUint32(0, false);
    let address: number = binary.view(_dotnetAddress.ipBytes(fields[1]).slice()).getUint32(0, false);
    let bits: number = _dotnetParsing.parseInt32(cidr[1], true);
    let mask: number = ((bits === 0) ? 0 : ((4294967295 << (((32 - bits) | 0))) >>> 0));
    return (((((address & mask) >>> 0)) === (((network & mask) >>> 0))) ? 1 : 0);
}

function main(): void {
    let fixtures: (string)[] = ["192.168.10.0/24 192.168.10.9", "192.168.10.0/24 192.168.11.9", "10.0.0.0/8 10.255.1.1", "0.0.0.0/0 99.22.1.2", "172.16.0.1/32 172.16.0.1", "172.16.0.1/32 172.16.0.2", "10.4.128.0/17 10.4.255.255", "10.4.128.0/17 10.4.127.255", "192.0.2.10/31 192.0.2.11", "192.0.2.10/31 192.0.2.12"];
    if (((((Run(fixtures[6]) !== 1) || (Run(fixtures[7]) !== 0)) || (Run(fixtures[8]) !== 1)) || (Run(fixtures[9]) !== 0))) {
        throw new Error("Main returned " + 1);
    }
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
