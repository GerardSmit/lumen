import * as _dotnetAddress from "./support/address.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let mailbox: { Host: string; User: string; DisplayName: string } = _dotnetAddress.mailbox(text);
    let hash: number = (mailbox.DisplayName.length >>> 0);
    for (const character of codeUnits(mailbox.User)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + character) >>> 0));
    }
    for (const character of codeUnits(mailbox.Host)) {
        (hash = (((Math.imul(hash, 31) >>> 0) + character) >>> 0));
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["Alice Smith \u003Calice@example.org\u003E", "bob@local.test", "\u0022Doe, Jane\u0022 \u003Cjane@example.com\u003E", "news\u002Blist@domain.test"];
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
