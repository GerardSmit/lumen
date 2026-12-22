import { closeSync, existsSync, mkdtempSync, openSync, rmdirSync, unlinkSync, writeSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export function withTemporaryFile<T>(action: (path: string) => T): T {
    const directory = mkdtempSync(join(tmpdir(), "lumen-native-parity-"));
    const path = join(directory, "fixture");
    try {
        return action(path);
    } finally {
        if (existsSync(path)) unlinkSync(path);
        rmdirSync(directory);
    }
}

export function withFile<T>(path: string, mode: string, action: (fd: number) => T): T {
    const fd = openSync(path, mode);
    try {
        return action(fd);
    } finally {
        closeSync(fd);
    }
}

export function writeAll(fd: number, source: Uint8Array, position: number | null): void {
    let written = 0;
    while (written < source.length) {
        const n = writeSync(fd, source, written, source.length - written, position === null ? null : position + written);
        if (n === 0) throw new Error("File write made no progress");
        written += n;
    }
}
