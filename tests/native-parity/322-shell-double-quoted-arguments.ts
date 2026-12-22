function Run(text: string): number {
    let quoted: boolean = false;
    let active: boolean = false;
    let length: number = 0;
    let hash: number = 0;
    for (let i: number = 0; (i < text.length); (i = ((i + 1) | 0))) {
        let unit: number = text.charCodeAt(i);
        if ((unit === 34)) {
            (quoted = (!quoted));
            (active = true);
        }
        else {
            if (((!quoted) && (unit === 32))) {
                if (active) {
                    (hash = (((((Math.imul(hash, 37) >>> 0) + length) >>> 0) + 1) >>> 0));
                }
                (active = false);
                (length = 0);
            }
            else {
                if (((quoted && (unit === 92)) && (((i + 1) | 0) < text.length))) {
                    (i = ((i + 1) | 0));
                }
                (active = true);
                (length = ((length + 1) >>> 0));
            }
        }
    }
    return (active ? (((((Math.imul(hash, 37) >>> 0) + length) >>> 0) + 1) >>> 0) : hash);
}

function main(): void {
    let fixtures: (string)[] = ["alpha beta", "one \u0022two words\u0022 end", "run \u0022a\\\u0022b\u0022", "  leading    gaps ", "f \u0022\u0022 z", "\u0022trail \\\\ slash\u0022"];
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
