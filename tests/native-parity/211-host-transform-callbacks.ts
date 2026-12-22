const EntityCount: number = 1024;

const FrameCount: number = 80;

class Position {
    X: number = 0;

    Y: number = 0;

    cloneValue(): Position { return Object.assign(Object.create(Position.prototype) as Position, { X: this.X, Y: this.Y }); }
}

type ReadPosition = (entity: number, position: { value: Position }) => boolean;

type WritePosition = (entity: number, position: Position) => void;

class Host {
    positions: (Position)[] = Array.from({ length: EntityCount }, () => new Position());

    constructor() {
        for (let entity: number = 0; (entity < EntityCount); (entity = ((entity + 1) | 0))) {
            (this.positions[entity] = Object.assign(new Position(), { X: (Math.imul(entity, 3) | 0), Y: (((Math.imul(entity, 7) | 0) & 4095) | 0) }));
        }
    }

    TryRead(entity: number, position: { value: Position }): boolean {
        (position.value = (this.positions[entity]).cloneValue());
        return ((((entity & 7) | 0)) !== 0);
    }

    Write(entity: number, position: Position): void {
        (this.positions[entity] = (position).cloneValue());
    }
}

function RunFrames(read: ReadPosition, write: WritePosition): bigint {
    let checksum: bigint = BigInt(0);
    for (let frame: number = 0; (frame < FrameCount); (frame = ((frame + 1) | 0))) {
        for (let entity: number = 0; (entity < EntityCount); (entity = ((entity + 1) | 0))) {
            let position: Position = new Position();
            if ((!read(entity, { get value(): Position { return position; }, set value(_reference1Value: Position) { position = _reference1Value; } }))) {
                continue;
            }
            (position.X = (((((position.X + ((((((entity + frame) | 0)) & 31) | 0))) | 0)) & 4095) | 0));
            (position.Y = (((((position.Y + (((position.X >> 5) | 0))) | 0)) & 4095) | 0));
            write(entity, (position).cloneValue());
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(position.X, 3) | 0) + (Math.imul(position.Y, 5) | 0)) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let host: Host = new Host();
    console.log(String(RunFrames(((_receiver: Host) => _receiver.TryRead.bind(_receiver))(host), ((_receiver: Host) => _receiver.Write.bind(_receiver))(host))));
    return;
}

main();
