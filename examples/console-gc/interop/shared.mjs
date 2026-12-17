export let current = nativeOrder(1);

export function advance(x) {
    current = current + x;
    return current;
}
