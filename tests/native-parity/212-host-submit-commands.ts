const EntityCount: number = 2048;

const BatchSize: number = 128;

const Frames: number = 64;

const CommandsPerFrame: number = 503;

class Command {
    Entity: number;

    Value: number;

    Replace: boolean;

    constructor(Entity: number = 0, Value: number = 0, Replace: boolean = false) {
        this.Entity = Entity;
        this.Value = Value;
        this.Replace = Replace;
    }

    equals(other: Command): boolean { return this.Entity === other.Entity && this.Value === other.Value && this.Replace === other.Replace; }

    cloneValue(): Command { return Object.assign(Object.create(Command.prototype) as Command, { Entity: this.Entity, Value: this.Value, Replace: this.Replace }); }
}

type SubmitCommands = (commands: (Command)[]) => void;

class Host {
    values: Int32Array = new Int32Array(EntityCount);

    Apply(commands: (Command)[]): void {
        for (const command of commands) {
            let value: { value: number } = (() => { const _reference1 = this.values; const _reference1Index = command.value.Entity; return { get value(): number { return _reference1[_reference1Index]; }, set value(_reference1Value: number) { _reference1[_reference1Index] = _reference1Value; } }; })();
            (value.value = (command.value.Replace ? command.value.Value : (((((value.value + command.value.Value) | 0)) & 4095) | 0)));
        }
    }

    Checksum(): bigint {
        let sum: bigint = BigInt(0);
        for (let entity: number = 0; (entity < this.values.length); (entity = ((entity + 1) | 0))) {
            (sum = BigInt.asIntN(64, (sum + BigInt((Math.imul((((entity + 1) | 0)), this.values[entity]) | 0)))));
        }
        return sum;
    }
}

function RunFrames(submit: SubmitCommands): void {
    let batch: (Command)[] = Array.from({ length: BatchSize }, () => new Command());
    let state: number = 1987;
    for (let frame: number = 0; (frame < Frames); (frame = ((frame + 1) | 0))) {
        let length: number = 0;
        for (let i: number = 0; (i < CommandsPerFrame); (i = ((i + 1) | 0))) {
            (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
            (batch[(length++)] = new Command(((((state >>> 21) >>> 0)) | 0), (((((((state >>> 8) >>> 0)) & 1023) >>> 0)) | 0), ((((state & 3) >>> 0)) === 0)));
            if ((length === batch.length)) {
                submit(batch);
                (length = 0);
            }
        }
        submit(batch.slice(0, length));
    }
}

function main(): void {
    let host: Host = new Host();
    RunFrames(((_receiver: Host) => _receiver.Apply.bind(_receiver))(host));
    console.log(String(host.Checksum()));
    return;
}

main();
