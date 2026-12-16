/**
 * @param {number} position
 * @param {number} speed
 * @returns {number}
 */
export function lumen_move(position, speed) {
    const next = position + speed;
    if (next >= 256) return next - 256;
    return next;
}
