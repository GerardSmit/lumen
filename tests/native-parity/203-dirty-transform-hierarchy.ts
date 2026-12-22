import * as numerics from "./support/numerics.ts";

const Nodes: number = 4093;

const Frames: number = 96;

function main(): void {
    let local: (numerics.Vector3)[] = new Array<numerics.Vector3>(Nodes).fill([0, 0, 0]);
    let world: (numerics.Vector3)[] = new Array<numerics.Vector3>(Nodes).fill([0, 0, 0]);
    let dirty: (boolean)[] = new Array<boolean>(Nodes).fill(false);
    let parent: Int32Array = new Int32Array(Nodes);
    for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
        (local[i] = ([Math.fround(((i % 23) | 0)), Math.fround(((i % 19) | 0)), Math.fround(((i % 17) | 0))] as numerics.Vector3));
        (parent[i] = (((((i - 1) | 0)) / 4) | 0));
        (dirty[i] = true);
    }
    let checksum: bigint = BigInt(0);
    for (let frame: number = 0; (frame < Frames); (frame = ((frame + 1) | 0))) {
        if ((((frame % 19) | 0) === 0)) {
            (local[0] = (local[0] + ([Math.fround(2), Math.fround(1), Math.fround(((-3) | 0))] as numerics.Vector3)));
            (dirty[0] = true);
        }
        for (let edit: number = 0; (edit < 37); (edit = ((edit + 1) | 0))) {
            let node: number = ((((((((Math.imul(frame, 7919) | 0) + (Math.imul(edit, 271) | 0)) | 0) + 31) | 0)) % Nodes) | 0);
            (local[node] = (local[node] + ([Math.fround(1), Math.fround(((-2) | 0)), Math.fround(3)] as numerics.Vector3)));
            (dirty[node] = true);
        }
        for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
            let p: number = parent[i];
            if ((i !== 0)) {
                (dirty[i] = Boolean(Number(dirty[i]) | Number(dirty[p])));
            }
            if ((!dirty[i])) {
                continue;
            }
            (world[i] = ((i === 0) ? local[i] : numerics.vectorBinary(world[p], local[i], "\u002B")));
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt(((i + (world[i][0] | 0)) | 0)) + BigInt.asIntN(64, (3n * BigInt((world[i][1] | 0)))))) + BigInt.asIntN(64, (5n * BigInt((world[i][2] | 0)))))))));
        }
        dirty.fill(false);
    }
    console.log(String(checksum));
    return;
}

main();
