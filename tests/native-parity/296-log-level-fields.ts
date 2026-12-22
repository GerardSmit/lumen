function Run(text: string): number {
    let separator: number = text.indexOf(String.fromCharCode(32));
    if ((separator < 0)) {
        return 0;
    }
    let level: number = ((value1: string) => { if ((value1 === "DEBUG")) return 1; if ((value1 === "INFO")) return 2; if ((value1 === "WARN")) return 3; if ((value1 === "ERROR")) return 4; if (true) return 0; throw new Error("Switch expression has no matching arm"); })(text.slice(0, 0 + separator));
    return (((Math.imul(level, 100) >>> 0) + ((((((text.length - separator) | 0) - 1) | 0)) >>> 0)) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["WARN render queue full", "INFO start frame", "ERROR audio underrun", "DEBUG before wait", "INVALID wrong format", ""];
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
