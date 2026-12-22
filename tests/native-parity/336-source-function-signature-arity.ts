function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function trimNet(text: string): string {
    let start = 0;
    let end = text.length;
    const space = (c: number): boolean =>
        (c >= 9 && c <= 13) || c === 32 || c === 133 || c === 160 || c === 5760 ||
        (c >= 8192 && c <= 8202) || c === 8232 || c === 8233 || c === 8239 ||
        c === 8287 || c === 12288;
    while (start < end && space(text.charCodeAt(start))) start++;
    while (end > start && space(text.charCodeAt(end - 1))) end--;
    return text.slice(start, end);
}

function Run(text: string): number {
    let begin: number = ((text.indexOf(String.fromCharCode(40)) + 1) | 0);
    let parameters: string = trimNet(text.slice(begin, begin + ((text.lastIndexOf(String.fromCharCode(41)) - begin) | 0)));
    if ((parameters.length === 0)) {
        return 0;
    }
    let arity: number = 1;
    let nested: number = 0;
    for (const character of codeUnits(parameters)) {
        if (((value1: number) => ((value1 === 60) || (value1 === 40)))(character)) {
            (nested = ((nested + 1) | 0));
        }
        else {
            if (((value2: number) => ((value2 === 62) || (value2 === 41)))(character)) {
                (nested = ((nested - 1) | 0));
            }
            else {
                if (((character === 44) && (nested === 0))) {
                    (arity = ((arity + 1) >>> 0));
                }
            }
        }
    }
    return arity;
}

function main(): void {
    let fixtures: (string)[] = ["void tick(float dt, int frame)", "int count()", "f(Dictionary\u003CK, V\u003E p, List\u003CTuple\u003Cint, int\u003E\u003E l)", "build(int x, (int, int) point, bool yes)", "span(ReadOnlySpan\u003Cbyte\u003E arena)"];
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
