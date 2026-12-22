function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function Run(text: string): number {
    let digits: number = 0;
    let total: number = 0;
    for (const unit of codeUnits(text)) {
        if ((unit === 45)) {
            continue;
        }
        if ((!(unit >= 48 && unit <= 57))) {
            return 0;
        }
        (total = ((total + (Math.imul((((unit - 48) | 0)), (((((((digits++) & 1) | 0)) === 0) ? 1 : 3))) | 0)) | 0));
    }
    return (((digits === 13) && (((total % 10) | 0) === 0)) ? 1 : 0);
}

function main(): void {
    let fixtures: (string)[] = ["9780140328721", "978-0-14-032872-1", "978-1-4028-9462-6", "9780140328722", "1234", "97801403A8721"];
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
