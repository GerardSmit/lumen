function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let hash: number = 2166136261;
    let insideTag: boolean = false;
    let quote: number = 0;
    for (const character of codeUnits(text)) {
        if (insideTag) {
            if ((quote !== 0)) {
                if ((quote === character)) {
                    (quote = 0);
                }
            }
            else {
                if (((value1: number) => ((value1 === 39) || (value1 === 34)))(character)) {
                    (quote = character);
                }
                else {
                    if ((character === 62)) {
                        (insideTag = false);
                    }
                }
            }
        }
        else {
            if ((character === 60)) {
                (insideTag = true);
            }
            else {
                (hash = (Math.imul((((hash ^ character) >>> 0)), 16777619) >>> 0));
            }
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["the \u003Cb\u003Equick\u003C/b\u003E brown \u003Cp title=\u0022\u003E\u0022\u003Efox\u003C/p\u003E.", "pure text", "\u003Cimg src=\u0027pic\u003Ejpg\u0027\u003ENext", "", "\u003Cp a=\u0022\u003E\u0022\u003Ea\u003C/p\u003E\u003Cp\u003Eb\u003C/p\u003E"];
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
