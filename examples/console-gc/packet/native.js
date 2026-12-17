// An AOT call crosses a typed import to the optional interpreter.
export function nativeUpdate(value) {
    return updateSlot(value + 1) * 2;
}
