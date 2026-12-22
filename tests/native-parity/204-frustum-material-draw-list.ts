const Nodes: number = 4093;

const Frames: number = 96;

function main(): void {
    let objects: ([number, number, number, number, number])[] = Array.from({ length: Nodes }, () => new ValueTuple());
    for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
        (objects[i] = ([((((((Math.imul(i, 751) | 0) % 383) | 0)) - 191) | 0), ((((((Math.imul(i, 577) | 0) % 257) | 0)) - 128) | 0), (((((Math.imul(i, 857) | 0) % 233) | 0) - 8) | 0), ((1 + ((i % 5) | 0)) | 0), (((Math.imul(i, 19) | 0) % 32) | 0)]).cloneValue());
    }
    let visible: ([number, number])[] = Array.from({ length: Nodes }, () => new ValueTuple());
    let drawList: Int32Array = new Int32Array(Nodes);
    let offsets: Int32Array = new Int32Array(32);
    let checksum: bigint = BigInt(0);
    for (let frame: number = 0; (frame < Frames); (frame = ((frame + 1) | 0))) {
        offsets.fill(0);
        let visibleCount: number = 0;
        let eyeX: number = (((((Math.imul(frame, 7) | 0) % 89) | 0) - 44) | 0);
        let eyeY: number = (((((Math.imul(frame, 5) | 0) % 61) | 0) - 30) | 0);
        for (let i: number = 0; (i < objects.length); (i = ((i + 1) | 0))) {
            let x: number = 0;
            let y: number = 0;
            let depth: number = 0;
            let radius: number = 0;
            let material: number = 0;
            ([x, y, depth, radius, material] = (objects[i]).cloneValue());
            if (((((((depth + radius) | 0) < 4) || (((depth - radius) | 0) > 195)) || ((Math.abs(((x - eyeX) | 0)) | 0) > ((depth + (Math.imul(2, radius) | 0)) | 0))) || ((Math.imul(2, (Math.abs(((y - eyeY) | 0)) | 0)) | 0) > ((depth + (Math.imul(3, radius) | 0)) | 0)))) {
                continue;
            }
            (visible[(visibleCount++)] = ([i, material]).cloneValue());
            (offsets[material] = ((offsets[material] + 1) | 0));
        }
        let offset: number = 0;
        for (let material: number = 0; (material < offsets.length); (material = ((material + 1) | 0))) {
            let count: number = offsets[material];
            (offsets[material] = offset);
            (offset = ((offset + count) | 0));
        }
        for (const [index, material] of visible.slice(0, (0 + visibleCount))) {
            (drawList[(() => { const prior = offsets[material]; offsets[material] = ((prior + 1) | 0); return prior; })()] = index);
        }
        for (let i: number = 0; (i < visibleCount); (i = ((i + 1) | 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((((i % 31) | 0) + 1) | 0)))) * BigInt((BigInt(((drawList[i] + 1) | 0)))))))));
        }
    }
    console.log(String(checksum));
    return;
}

main();
