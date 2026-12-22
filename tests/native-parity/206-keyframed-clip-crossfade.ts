import * as numerics from "./support/numerics.ts";

const Nodes: number = 4093;

const Frames: number = 96;

function Sample(keys: (numerics.Vector3)[], time: number): numerics.Vector3 {
    let index: number = ((time / 16) | 0);
    return numerics.vectorLerp(keys[index], keys[((index + 1) | 0)], Math.fround((Math.fround((Math.fround(((time % 16) | 0)))) / Math.fround(16))));
}

function main(): void {
    let keys: (numerics.Vector3)[] = new Array<numerics.Vector3>((Math.imul(32, 5) | 0)).fill([0, 0, 0]);
    for (let i: number = 0; (i < keys.length); (i = ((i + 1) | 0))) {
        (keys[i] = ([Math.fround((((((Math.imul(i, 19) | 0) % 61) | 0) - 30) | 0)), Math.fround((((((Math.imul(i, 23) | 0) % 73) | 0) - 36) | 0)), Math.fround((((((Math.imul(i, 29) | 0) % 83) | 0) - 41) | 0))] as numerics.Vector3));
    }
    let poses: (numerics.Vector3)[] = new Array<numerics.Vector3>(Nodes).fill([0, 0, 0]);
    let checksum: number = 2166136261;
    for (let frame: number = 0; (frame < Frames); (frame = ((frame + 1) | 0))) {
        let blend: number = Math.fround((Math.fround((Math.fround(((frame % 32) | 0)))) / Math.fround(32)));
        for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
            let clip: number = ((((((Math.imul(i, 11) | 0) + ((frame / 32) | 0)) | 0)) & 31) | 0);
            let next: number = (((((clip + 1) | 0)) & 31) | 0);
            let time: number = (((((frame + (Math.imul(i, 13) | 0)) | 0)) & 63) | 0);
            let nextTime: number = (((((time + 19) | 0)) & 63) | 0);
            let a: numerics.Vector3 = Sample(keys.slice((Math.imul(clip, 5) | 0), ((Math.imul(clip, 5) | 0) + 5)), time);
            let b: numerics.Vector3 = Sample(keys.slice((Math.imul(next, 5) | 0), ((Math.imul(next, 5) | 0) + 5)), nextTime);
            (poses[i] = numerics.vectorLerp(a, b, blend));
        }
        (checksum = Mix(checksum, frame));
        for (let node: number = 0; (node < poses.length); (node = ((node + 1) | 0))) {
            let pose: numerics.Vector3 = poses[node];
            (checksum = Mix(checksum, node));
            (checksum = Mix(checksum, ((Math.fround((Math.fround(512) * pose[0]))) | 0)));
            (checksum = Mix(checksum, ((Math.fround((Math.fround(512) * pose[1]))) | 0)));
            (checksum = Mix(checksum, ((Math.fround((Math.fround(512) * pose[2]))) | 0)));
        }
    }
    console.log(String(checksum));
    return;
}

function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

main();
