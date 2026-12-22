function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let stack: Uint16Array = new Uint16Array(text.length);
    let used: number = 0;
    for (const unit of codeUnits(text)) {
        let closer: number = ((value1: number) => { if ((value1 === 40)) return 41; if ((value1 === 91)) return 93; if ((value1 === 123)) return 125; if (true) return 0; throw new Error("Switch expression has no matching arm"); })(unit);
        if ((closer !== 0)) {
            (stack[(used++)] = closer);
        }
        else {
            if (((value2: number) => (((value2 === 41) || (value2 === 93)) || (value2 === 125)))(unit)) {
                if (((used === 0) || (stack[(used = ((used - 1) | 0))] !== unit))) {
                    return 0;
                }
            }
        }
    }
    return ((used === 0) ? 1 : 0);
}

function main(): void {
    let fixtures: (string)[] = ["if (a[x]) { f(); }", "{ [ ( ] ) }", "[x] bare", "a]", "()[]{}", "(", ""];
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
