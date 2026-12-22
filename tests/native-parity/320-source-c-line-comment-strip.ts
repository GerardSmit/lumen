function Run(text: string): number {
    let quoted: boolean = false;
    let hash: number = 0;
    for (let i: number = 0; (i < text.length); (i = ((i + 1) | 0))) {
        let unit: number = text.charCodeAt(i);
        if (((((!quoted) && (unit === 47)) && (((i + 1) | 0) < text.length)) && (text.charCodeAt(((i + 1) | 0)) === 47))) {
            let newline: number = text.indexOf(String.fromCharCode(10), ((i + 2) | 0));
            if ((newline < 0)) {
                break;
            }
            (i = newline);
            (unit = 10);
        }
        (hash = (((Math.imul(hash, 31) >>> 0) + unit) >>> 0));
        if ((unit === 34)) {
            (quoted = (!quoted));
        }
        else {
            if (((quoted && (unit === 92)) && (((i + 1) | 0) < text.length))) {
                (hash = (((Math.imul(hash, 31) >>> 0) + text.charCodeAt((i = ((i + 1) | 0)))) >>> 0));
            }
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["int x = 1; // note\nreturn x;", "var url = \u0022http://test\u0022;\nnext", "x = \u0022quoted \\\u0022 // inside\u0022; // outside", "//// one\n//two", ""];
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
