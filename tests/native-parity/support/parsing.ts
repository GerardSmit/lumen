import { trimWhitespace } from "./text.ts";

type Ref<T> = { value: T };

export function tryParseInt(text: string | null, output: Ref<number>, signed: boolean, trim = true): boolean {
    const prepared = text === null ? "" : trim ? trimWhitespace(text) : text;
    const value = /^[+-]?[0-9]+$/.test(prepared) ? Number(prepared) : NaN;
    const valid = signed ? value >= -2147483648 && value <= 2147483647 : value >= 0 && value <= 4294967295;
    output.value = valid ? value || 0 : 0;
    return valid;
}

export function parseInt32(text: string, signed: boolean): number {
    const result = { value: 0 };
    if (!tryParseInt(text, result, signed)) throw new RangeError("Invalid 32-bit integer");
    return result.value;
}

export function parseInteger(text: string, signed: boolean, bits: 32 | 64, hexadecimal: boolean): number | bigint {
    const prepared = trimWhitespace(text);
    const pattern = hexadecimal ? /^[0-9a-f]+$/i : /^[+-]?[0-9]+$/;
    if (!pattern.test(prepared)) throw new RangeError("Invalid integer");
    const value = BigInt(hexadecimal ? "0x" + prepared : prepared);
    const limit = 1n << BigInt(bits);
    let result = value;
    if (hexadecimal) {
        if (value >= limit) throw new RangeError("Integer overflow");
        if (signed) result = BigInt.asIntN(bits, value);
    } else {
        const minimum = signed ? -(limit / 2n) : 0n;
        const maximum = signed ? limit / 2n - 1n : limit - 1n;
        if (value < minimum || value > maximum) throw new RangeError("Integer overflow");
    }
    return bits === 32 ? Number(result) : result;
}

export function formatNumber(value: number | bigint, format: string, bits: number): string {
    const code = format[0] ?? "G";
    const precision = format.length > 1 ? Number(format.slice(1)) : 0;
    const negative = value < 0;
    if (code === "d" || code === "D") {
        return (negative ? "-" : "") + String(negative ? -value : value).padStart(precision, "0");
    }
    if (code === "x" || code === "X" || code === "b" || code === "B") {
        const radix = code.toLowerCase() === "x" ? 16 : 2;
        const n = negative ? BigInt.asUintN(bits, BigInt(value)) : BigInt(value);
        let digits = n.toString(radix).padStart(precision, "0");
        if (code === "X") digits = digits.toUpperCase();
        return digits;
    }
    if (code === "f" || code === "F") return Number(value).toFixed(format.length > 1 ? precision : 2);
    if (code === "G" || code === "g") return String(value);
    throw new RangeError("Unsupported numeric format " + format);
}

export class StringBuilder {
    private pieces: string[] = [];

    constructor(initial = "") {
        if (initial !== "") this.pieces.push(initial);
    }

    get Length(): number { return this.pieces.reduce((length, part) => length + part.length, 0); }
    Append(text: string): this { this.pieces.push(text); return this; }
    Clear(): this { this.pieces.length = 0; return this; }
    ToString(): string { return this.pieces.join(""); }
}

export interface Group {
    Value: string;
    Length: number;
    Success: boolean;
}

export interface Match extends Group {
    Groups: Group[];
    Index: number;
}

function group(value: string | undefined): Group {
    return { Value: value ?? "", Length: value?.length ?? 0, Success: value !== undefined };
}

function match(result: RegExpExecArray | null): Match {
    return {
        ...group(result?.[0]),
        Groups: result === null ? [group(undefined)] : Array.from(result, group),
        Index: result?.index ?? 0,
    };
}

export class Regex {
    private readonly flags: string;
    private readonly pattern: string;

    constructor(pattern: string, options = 0) {
        this.pattern = pattern;
        this.flags = (options & 1 ? "i" : "") + (options & 2 ? "m" : "") + (options & 16 ? "s" : "");
    }

    Match(text: string): Match { return match(new RegExp(this.pattern, this.flags).exec(text)); }
    IsMatch(text: string): boolean { return new RegExp(this.pattern, this.flags).test(text); }

    Matches(text: string): Match[] {
        return Array.from(text.matchAll(new RegExp(this.pattern, this.flags + "g")), match);
    }

    Count(text: string): number {
        let count = 0;
        for (const _ of text.matchAll(new RegExp(this.pattern, this.flags + "g"))) count++;
        return count;
    }

    Replace(text: string, replacement: string | ((m: Match) => string)): string {
        const pattern = new RegExp(this.pattern, this.flags + "g");
        if (typeof replacement === "string") return text.replace(pattern, replacement);
        let output = "";
        let start = 0;
        for (const position of text.matchAll(pattern)) {
            const index = position.index ?? 0;
            output += text.slice(start, index) + replacement(match(position));
            start = index + position[0].length;
        }
        return output + text.slice(start);
    }
}
