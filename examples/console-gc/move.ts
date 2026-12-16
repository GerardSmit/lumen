export function lumen_move(position: number, speed: number): number {
    const next = position + speed;
    if (next >= 256) return next - 256;
    return next;
}
