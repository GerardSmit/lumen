function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let location: Int32Array = new Int32Array(3);
    let distance: Int32Array = new Int32Array(3);
    let speed: Int32Array = new Int32Array(3);
    let signs: Int32Array = new Int32Array(3);
    for (let i: number = 0; (((i + 3) | 0) < n); (i = ((i + 4) | 0))) {
        let occupied: number = x[((i + 3) | 0)];
        let visits: number = 0;
        let found: number = ((-1) | 0);
        for (let axis: number = 0; (axis < 3); (axis = ((axis + 1) | 0))) {
            (location[axis] = 1);
            (distance[axis] = 1);
            (speed[axis] = (Math.abs(x[((i + axis) | 0)]) | 0));
            (signs[axis] = ((x[((i + axis) | 0)] < 0) ? ((-1) | 0) : 1));
        }
        while (((((((location[0] >= 0) && (location[0] < 4)) && (location[1] >= 0)) && (location[1] < 4)) && (location[2] >= 0)) && (location[2] < 4))) {
            let position: number = ((((location[0] + (Math.imul(4, location[1]) | 0)) | 0) + (Math.imul(16, location[2]) | 0)) | 0);
            (visits = ((visits + 1) | 0));
            if ((((((((occupied + 64) | 0)) & (((1 << (((((((Math.imul(position, 5) | 0) + ((position / 4) | 0)) | 0)) & 7) | 0))) | 0))) | 0)) !== 0)) {
                (found = position);
                break;
            }
            let first: number = ((-1) | 0);
            for (let axis: number = 0; (axis < 3); (axis = ((axis + 1) | 0))) {
                if (((speed[axis] > 0) && (((first < 0) || ((Math.imul(distance[axis], speed[first]) | 0) < (Math.imul(distance[first], speed[axis]) | 0)))))) {
                    (first = axis);
                }
            }
            if ((first < 0)) {
                break;
            }
            let leadDistance: number = distance[first];
            let leadSpeed: number = speed[first];
            for (let axis: number = 0; (axis < 3); (axis = ((axis + 1) | 0))) {
                if (((speed[axis] > 0) && ((Math.imul(distance[axis], leadSpeed) | 0) === (Math.imul(leadDistance, speed[axis]) | 0)))) {
                    (location[axis] = ((location[axis] + signs[axis]) | 0));
                    (distance[axis] = ((distance[axis] + 2) | 0));
                }
            }
        }
        (hash = Mix(Mix(hash, found), visits));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 4, 4, 4, 4, 4, 4]);
    let values: Int32Array = new Int32Array([1, 1, 1, ((-64) | 0), 1, 1, 0, ((-64) | 0), 0, 0, 0, ((-64) | 0), ((-4) | 0), 4, 4, ((-64) | 0), 0, 4, 0, 64, 1, 1, 0, ((-63) | 0)]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490615;
    let block: Int32Array = new Int32Array(147);
    for (let length: number = 21; (length <= block.length); (length = ((length + 1) | 0))) {
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            (state = ((state ^ ((state << 13) >>> 0)) >>> 0));
            (state = ((state ^ ((state >>> 17) >>> 0)) >>> 0));
            (state = ((state ^ ((state << 5) >>> 0)) >>> 0));
            (block[i] = (((((((((state >>> 8) >>> 0)) % 129) >>> 0)) | 0) - 64) | 0));
        }
        (checksum = Mix(checksum, (Run(block.subarray(0, (0 + length))) | 0)));
    }
    console.log(String(checksum));
    return;
}

main();
