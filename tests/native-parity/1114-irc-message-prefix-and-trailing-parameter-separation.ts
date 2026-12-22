function Project(input: string): string {
    let fields: (string)[] = [];
    let cursor: number = 0;
    let host: string = "-";
    if (input.startsWith(String.fromCharCode(58))) {
        let end: number = input.indexOf(String.fromCharCode(32));
        if ((end < 0)) {
            return "invalid";
        }
        (host = input.slice(1, end));
        (cursor = ((end + 1) | 0));
    }
    while ((cursor < input.length)) {
        while (((cursor < input.length) && (input.charCodeAt(cursor) === 32))) {
            (cursor = ((cursor + 1) | 0));
        }
        if ((cursor >= input.length)) {
            break;
        }
        if ((input.charCodeAt(cursor) === 58)) {
            fields.push(input.slice((((cursor + 1) | 0))));
            break;
        }
        let next: number = input.indexOf(String.fromCharCode(32), cursor);
        if ((next < 0)) {
            (next = input.length);
        }
        fields.push(input.slice(cursor, next));
        (cursor = next);
    }
    return ((fields.length === 0) ? "invalid" : ((host + "|") + Array.from(fields).join("|")));
}

const Examples: ([string, string])[] = [[":nick!u@host PRIVMSG #room :hello world", "nick!u@host|PRIVMSG|#room|hello world"], ["PING :server", "-|PING|server"], ["NOTICE #chat :", "-|NOTICE|#chat|"], ["CMD a:b    x", "-|CMD|a:b|x"], [":host", "invalid"], ["", "invalid"]];

function Run(): number {
    let hash: number = 2166136261;
    for (const [input, expected] of Examples) {
        let result: string = Project(input);
        if ((!(result === expected))) {
            throw new Error(("" + "For \u0027" + input + "\u0027 got \u0027" + result + "\u0027, expected \u0027" + expected + "\u0027."));
        }
        for (const value of new TextEncoder().encode(result)) {
            (hash = (Math.imul((((hash ^ value) >>> 0)), 16777619) >>> 0));
        }
        (hash = (Math.imul((((hash ^ 255) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let checksum: bigint = BigInt(0);
    for (let repeat: number = 0; (repeat < 256); (repeat = ((repeat + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run()))));
    }
    console.log(String(checksum));
    return;
}

main();
