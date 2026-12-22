import * as _dotnetText from "./support/text.ts";

function Run(text: string): number {
    let pair: (string)[] = _dotnetText.split(text, 124, 0, 2);
    let glob: string = pair[0];
    let value: string = pair[1];
    let pattern: number = 0;
    let index: number = 0;
    let star: number = ((-1) | 0);
    let restart: number = ((-1) | 0);
    while ((index < value.length)) {
        if (((pattern < glob.length) && (((glob.charCodeAt(pattern) === 63) || (glob.charCodeAt(pattern) === value.charCodeAt(index)))))) {
            (pattern = ((pattern + 1) | 0));
            (index = ((index + 1) | 0));
        }
        else {
            if (((pattern < glob.length) && (glob.charCodeAt(pattern) === 42))) {
                (star = (pattern++));
                (restart = index);
            }
            else {
                if ((star >= 0)) {
                    (pattern = ((star + 1) | 0));
                    (index = (restart = ((restart + 1) | 0)));
                }
                else {
                    return 0;
                }
            }
        }
    }
    while (((pattern < glob.length) && (glob.charCodeAt(pattern) === 42))) {
        (pattern = ((pattern + 1) | 0));
    }
    return ((pattern === glob.length) ? 1 : 0);
}

function main(): void {
    let fixtures: (string)[] = ["a?c|abc", "*.log|frame.log", "a*b*c|axbyzc", "a*?z|az", "a*?z|abz", "*end|middle", "*|", "level-??.bin|level-12.bin"];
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
