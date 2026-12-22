import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let enabled: boolean = true;
    let parents: (boolean)[] = [];
    let hash: number = 0;
    for (const line of _dotnetText.lines(text.slice())) {
        if (line.startsWith("#if ")) {
            parents.push(enabled);
            (enabled = (enabled && (line.slice(4) === "AA")));
        }
        else {
            if ((line === "#else")) {
                (enabled = (parents[parents.length - 1] && (!enabled)));
            }
            else {
                if ((line === "#endif")) {
                    (enabled = parents.pop()!);
                }
                else {
                    if (enabled) {
                        for (const character of codeUnits(line)) {
                            (hash = (Math.imul((((hash ^ character) >>> 0)), 16777619) >>> 0));
                        }
                        (hash = (Math.imul((((hash ^ 256) >>> 0)), 16777619) >>> 0));
                    }
                }
            }
        }
    }
    return hash;
}

function main(): void {
    let fixtures: (string)[] = ["#if AA\nwhen true\n#else\notherwise\n#endif", "normal\n#if OFF\nskip\n#endif\nmore", "#if AA\n#if OFF\nskip\n#else\ninside\n#endif\n#endif", "no-op", "", "#if OFF\n#if AA\nleaked-true\n#else\nleaked-else\n#endif\n#if OFF\nleaked-false\n#else\nleaked-nested-else\n#endif\n#else\nactive\n#endif"];
    if ((Run(fixtures[fixtures.length - 1]) !== Run("active"))) {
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
