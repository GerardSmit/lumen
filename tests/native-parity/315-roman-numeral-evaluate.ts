function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let value: number = 0;
    let previous: number = 0;
    for (const unit of codeUnits(text.slice())) {
        let digit: number = ((value1: number) => { if ((value1 === 73)) return 1; if ((value1 === 86)) return 5; if ((value1 === 88)) return 10; if ((value1 === 76)) return 50; if ((value1 === 67)) return 100; if ((value1 === 68)) return 500; if ((value1 === 77)) return 1000; if (true) return 0; throw new Error("Switch expression has no matching arm"); })(unit);
        (value = ((value + ((digit - (((digit > previous) ? (Math.imul(2, previous) | 0) : 0))) | 0)) | 0));
        (previous = digit);
    }
    return (value >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["I", "IV", "IX", "XL", "XCIX", "MCMXCIX", "MMXXVI", "MDCLXVI"];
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
