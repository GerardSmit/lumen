class Trigger {
    Entity: number;

    Strength: number;

    constructor(Entity: number = 0, Strength: number = 0) {
        this.Entity = Entity;
        this.Strength = Strength;
    }

    equals(other: Trigger): boolean { return this.Entity === other.Entity && this.Strength === other.Strength; }

    cloneValue(): Trigger { return Object.assign(Object.create(Trigger.prototype) as Trigger, { Entity: this.Entity, Strength: this.Strength }); }
}

class Listeners {
    Audio: bigint = 0n;

    Animation: bigint = 0n;

    Telemetry: bigint = 0n;

    PlaySound(trigger: Trigger): void {
        (this.Audio = BigInt.asIntN(64, (this.Audio + BigInt((Math.imul(trigger.Strength, (((1 + (((trigger.Entity & 7) | 0))) | 0))) | 0)))));
    }

    MoveActor(trigger: Trigger): void {
        (this.Animation = BigInt.asIntN(64, (this.Animation + BigInt((((Math.imul(3, trigger.Entity) | 0) + trigger.Strength) | 0)))));
    }

    RecordTrigger(trigger: Trigger): void {
        (this.Telemetry = BigInt.asIntN(64, (this.Telemetry + BigInt(((1 + (((trigger.Strength >> 4) | 0))) | 0)))));
    }
}

function Dispatch(subscribers: ((obj: Trigger) => void)[]): void {
    let state: number = 4811;
    for (let frame: number = 0; (frame < 64); (frame = ((frame + 1) | 0))) {
        for (let i: number = 0; (i < 384); (i = ((i + 1) | 0))) {
            (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
            let trigger: Trigger = new Trigger((((((((state >>> 16) >>> 0)) & 1023) >>> 0)) | 0), (((((((state >>> 2) >>> 0)) & 4095) >>> 0)) | 0));
            subscribers[((state >>> 30) >>> 0)]((trigger).cloneValue());
        }
    }
}

function main(): void {
    let listeners: Listeners = new Listeners();
    let audio: (obj: Trigger) => void = ((_receiver: Listeners) => _receiver.PlaySound.bind(_receiver))(listeners);
    let animation: (obj: Trigger) => void = ((_receiver: Listeners) => _receiver.MoveActor.bind(_receiver))(listeners);
    let telemetry: (obj: Trigger) => void = ((_receiver: Listeners) => _receiver.RecordTrigger.bind(_receiver))(listeners);
    let subscribers: ((obj: Trigger) => void)[] = [((_left: (obj: Trigger) => void, _right: (obj: Trigger) => void) => (...args: Parameters<(obj: Trigger) => void>) => { _left(...args); return _right(...args); })(audio, telemetry), animation, ((_left: (obj: Trigger) => void, _right: (obj: Trigger) => void) => (...args: Parameters<(obj: Trigger) => void>) => { _left(...args); return _right(...args); })(((_left: (obj: Trigger) => void, _right: (obj: Trigger) => void) => (...args: Parameters<(obj: Trigger) => void>) => { _left(...args); return _right(...args); })(audio, animation), telemetry), telemetry];
    Dispatch(subscribers);
    console.log(String(listeners.Audio));
    console.log(String(listeners.Animation));
    console.log(String(listeners.Telemetry));
    return;
}

main();
