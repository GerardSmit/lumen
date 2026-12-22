function Run(text: string): number {
    let quoted: boolean = false;
    let checksum: number = 17;
    let length: number = 0;
    for (let i: number = 0; (i < text.length); (i = ((i + 1) | 0))) {
        let character: number = text.charCodeAt(i);
        if ((character === 34)) {
            if (((quoted && (((i + 1) | 0) < text.length)) && (text.charCodeAt(((i + 1) | 0)) === 34))) {
                (i = ((i + 1) | 0));
                (length = ((length + 1) >>> 0));
            }
            else {
                (quoted = (!quoted));
            }
        }
        else {
            if (((character === 44) && (!quoted))) {
                (checksum = (((Math.imul(checksum, 37) >>> 0) + length) >>> 0));
                (length = 0);
            }
            else {
                (length = ((length + 1) >>> 0));
            }
        }
    }
    return (((Math.imul(checksum, 37) >>> 0) + length) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["a,b,,c", "\u0022a,b\u0022,z", "\u0022ab\u0022\u0022cd\u0022,,,", "\u0022a\r\nb\u0022,tail", "", "\u0022\u0022"];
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
