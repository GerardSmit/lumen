type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };
type Ref<T> = { value: T };

export class JsonElement {
    private readonly value: JsonValue | undefined;

    constructor(value?: JsonValue) {
        this.value = value;
    }

    get ValueKind(): number {
        if (this.value === undefined) return 0;
        if (this.value === null) return 7;
        if (Array.isArray(this.value)) return 2;
        switch (typeof this.value) {
            case "object": return 1;
            case "string": return 3;
            case "number": return 4;
            default: return this.value ? 5 : 6;
        }
    }

    GetArrayLength(): number {
        if (!Array.isArray(this.value)) throw new TypeError("Expected a JSON array");
        return this.value.length;
    }

    *EnumerateArray(): IterableIterator<JsonElement> {
        if (!Array.isArray(this.value)) throw new TypeError("Expected a JSON array");
        for (const item of this.value) yield new JsonElement(item);
    }

    GetProperty(key: string): JsonElement {
        const result = { value: new JsonElement() };
        if (!this.TryGetProperty(key, result)) throw new RangeError("Missing JSON property");
        return result.value;
    }

    GetInt32(): number {
        if (typeof this.value !== "number" || !Number.isInteger(this.value) ||
            this.value < -2147483648 || this.value > 2147483647) throw new RangeError("Expected a JSON int32");
        return this.value;
    }

    GetString(): string | null {
        if (typeof this.value !== "string" && this.value !== null) throw new TypeError("Expected a JSON string");
        return this.value;
    }

    GetBoolean(): boolean {
        if (typeof this.value !== "boolean") throw new TypeError("Expected a JSON boolean");
        return this.value;
    }

    GetSingle(): number {
        if (typeof this.value !== "number") throw new TypeError("Expected a JSON number");
        return Math.fround(this.value);
    }

    at(index: number): JsonElement {
        if (!Array.isArray(this.value)) throw new TypeError("Expected a JSON array");
        if (index < 0 || index >= this.value.length) throw new RangeError("JSON index out of bounds");
        return new JsonElement(this.value[index]);
    }

    TryGetProperty(key: string, result: Ref<JsonElement>): boolean {
        const object = this.value;
        const present = object !== null && object !== undefined && typeof object === "object" &&
            !Array.isArray(object) && Object.hasOwn(object, key);
        result.value = present ? new JsonElement((object as { [key: string]: JsonValue })[key]) : new JsonElement();
        return present;
    }

    TryGetUInt32(result: Ref<number>): boolean {
        const value = this.value;
        const valid = typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 0xFFFFFFFF;
        result.value = valid ? value : 0;
        return valid;
    }

    ValueEquals(value: string): boolean {
        return typeof this.value === "string" && this.value === value;
    }
}

export class JsonDocument {
    readonly RootElement: JsonElement;

    private constructor(root: JsonValue) {
        this.RootElement = new JsonElement(root);
    }

    static Parse(text: string): JsonDocument {
        return new JsonDocument(JSON.parse(text));
    }
}
