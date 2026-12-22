const ticksPerSecond = 10_000_000n;
const ticksPerMinute = 60n * ticksPerSecond;
const ticksPerDay = 1440n * ticksPerMinute;
const fileTimeEpoch = -116_444_736_000_000_000n;

export type OffsetTime = { local: bigint; offset: bigint };

function floorDivide(value: bigint, divisor: bigint): bigint {
    const quotient = value / divisor;
    return value < 0n && value % divisor !== 0n ? quotient - 1n : quotient;
}

export function date(year: number, month: number, day: number, hour = 0, minute = 0, second = 0): bigint {
    const value = new Date(0);
    value.setUTCFullYear(year, month - 1, day);
    value.setUTCHours(hour, minute, second, 0);
    return BigInt(value.getTime()) * 10_000n;
}

function asDate(ticks: bigint): Date {
    return new Date(Number(floorDivide(ticks, 10_000n)));
}

export function year(ticks: bigint): number { return asDate(ticks).getUTCFullYear(); }
export function month(ticks: bigint): number { return asDate(ticks).getUTCMonth() + 1; }
export function day(ticks: bigint): number { return asDate(ticks).getUTCDate(); }
export function dayOfWeek(ticks: bigint): number { return asDate(ticks).getUTCDay(); }
export function dayNumber(ticks: bigint): number { return Number(floorDivide(ticks, ticksPerDay)) + 719162; }
export function dayOfYear(ticks: bigint): number { return 1 + Number(floorDivide(ticks - date(year(ticks), 1, 1), ticksPerDay)); }
export function hour(ticks: bigint): number { return asDate(ticks).getUTCHours(); }
export function minute(ticks: bigint): number { return asDate(ticks).getUTCMinutes(); }
export function second(ticks: bigint): number { return asDate(ticks).getUTCSeconds(); }

export function isLeapYear(year: number): boolean {
    return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
}

export function daysInMonth(year: number, month: number): number {
    const lengths = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    return month === 2 && isLeapYear(year) ? 29 : lengths[month - 1];
}

export function addDays(ticks: bigint, days: number): bigint {
    return ticks + BigInt(Math.trunc(days * Number(ticksPerDay)));
}

export function addYears(ticks: bigint, years: number): bigint {
    const targetYear = year(ticks) + years;
    const targetMonth = month(ticks);
    const targetDay = Math.min(day(ticks), daysInMonth(targetYear, targetMonth));
    const intraDay = ticks - floorDivide(ticks, ticksPerDay) * ticksPerDay;
    return date(targetYear, targetMonth, targetDay) + intraDay;
}

export function addMonths(ticks: bigint, months: number): bigint {
    const adjusted = month(ticks) - 1 + months;
    const targetYear = year(ticks) + Math.floor(adjusted / 12);
    const targetMonth = (adjusted % 12 + 12) % 12 + 1;
    const targetDay = Math.min(day(ticks), daysInMonth(targetYear, targetMonth));
    const intraDay = ticks - floorDivide(ticks, ticksPerDay) * ticksPerDay;
    return date(targetYear, targetMonth, targetDay) + intraDay;
}

export function datePart(ticks: bigint): bigint {
    return floorDivide(ticks, ticksPerDay) * ticksPerDay;
}

export function weekdayName(day: number): string {
    return ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][day];
}

export function formatDate(ticks: bigint): string {
    return String(year(ticks)).padStart(4, "0") + "-" +
        String(month(ticks)).padStart(2, "0") + "-" + String(day(ticks)).padStart(2, "0");
}

export function tryParseDate(text: string, result: { value: bigint }): boolean {
    result.value = date(1, 1, 1);
    const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
    if (match === null) return false;
    const [, y, m, d] = match.map(Number);
    if (y < 1 || m < 1 || m > 12 || d < 1 || d > daysInMonth(y, m)) return false;
    result.value = date(y, m, d);
    return true;
}

export function parseOffset(text: string): OffsetTime {
    const parsed = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})([+-])(\d{2}):(\d{2})$/.exec(text);
    if (parsed === null) throw new RangeError("Invalid ISO offset date");
    const [, y, m, d, h, min, s] = parsed.map(Number);
    const offset = BigInt(Number(parsed[8]) * 60 + Number(parsed[9])) * ticksPerMinute * (parsed[7] === "-" ? -1n : 1n);
    return offsetTime(y, m, d, h, min, s, offset);
}

export function parseClock(text: string): bigint {
    const parsed = /^(\d{2}):(\d{2}):(\d{2})$/.exec(text);
    if (parsed === null) throw new RangeError("Invalid clock duration");
    return BigInt(Number(parsed[1]) * 3600 + Number(parsed[2]) * 60 + Number(parsed[3])) * ticksPerSecond;
}

export function isoYear(ticks: bigint): number {
    return year(addDays(ticks, 3 - (dayOfWeek(ticks) + 6) % 7));
}

export function isoWeek(ticks: bigint): number {
    return 1 + Math.floor((dayOfYear(addDays(ticks, 3 - (dayOfWeek(ticks) + 6) % 7)) - 1) / 7);
}

export function offsetTime(year: number, month: number, day: number, hour: number, minute: number,
                           second: number, offset: bigint): OffsetTime {
    return { local: date(year, month, day, hour, minute, second), offset };
}

export function unixSeconds(time: OffsetTime): bigint {
    return floorDivide(time.local - time.offset, ticksPerSecond);
}

export function changeOffset(time: OffsetTime, offset: bigint): OffsetTime {
    return { local: time.local - time.offset + offset, offset };
}

export function fromFileTime(ticks: bigint): bigint { return ticks + fileTimeEpoch; }
export function toFileTime(ticks: bigint): bigint { return ticks - fileTimeEpoch; }

export function timeBetween(time: bigint, start: bigint, end: bigint): boolean {
    return start <= end ? time >= start && time < end : time >= start || time < end;
}
