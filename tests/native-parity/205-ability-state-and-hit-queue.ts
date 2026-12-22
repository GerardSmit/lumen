const Nodes: number = 4093;

const Frames: number = 96;

class Actor {
    Health: number = 0;

    Energy: number = 0;

    Cooldown: number = 0;

    cloneValue(): Actor { return Object.assign(Object.create(Actor.prototype) as Actor, { Health: this.Health, Energy: this.Energy, Cooldown: this.Cooldown }); }
}

function main(): void {
    let actors: (Actor)[] = Array.from({ length: Nodes }, () => new Actor());
    let events: ([number, number])[] = Array.from({ length: Nodes }, () => new ValueTuple());
    for (let i: number = 0; (i < Nodes); (i = ((i + 1) | 0))) {
        (actors[i] = Object.assign(new Actor(), { Health: ((72 + ((i % 45) | 0)) | 0), Energy: ((i % 31) | 0), Cooldown: ((i % 9) | 0) }));
    }
    let checksum: bigint = BigInt(0);
    for (let tick: number = 0; (tick < Frames); (tick = ((tick + 1) | 0))) {
        let eventCount: number = 0;
        for (let i: number = 0; (i < actors.length); (i = ((i + 1) | 0))) {
            let actor: { value: Actor } = (() => { const _reference1 = actors; const _reference1Index = i; return { get value(): Actor { return _reference1[_reference1Index]; }, set value(_reference1Value: Actor) { _reference1[_reference1Index] = _reference1Value; } }; })();
            if ((actor.value.Health === 0)) {
                continue;
            }
            (actor.value.Energy = (Math.min(40, ((actor.value.Energy + 3) | 0)) | 0));
            if ((actor.value.Cooldown > 0)) {
                (actor.value.Cooldown = ((actor.value.Cooldown - 1) | 0));
            }
            if (((actor.value.Cooldown !== 0) || (actor.value.Energy < 15))) {
                continue;
            }
            (actor.value.Energy = ((actor.value.Energy - 15) | 0));
            (actor.value.Cooldown = ((3 + ((i % 5) | 0)) | 0));
            (events[(eventCount++)] = ([((((((((Math.imul(i, 73) | 0) + (Math.imul(tick, 29) | 0)) | 0) + 7) | 0)) % Nodes) | 0), ((3 + ((i % 11) | 0)) | 0)]).cloneValue());
        }
        for (const [target, damage] of events.slice(0, (0 + eventCount))) {
            let actor: { value: Actor } = (() => { const _reference2 = actors; const _reference2Index = target; return { get value(): Actor { return _reference2[_reference2Index]; }, set value(_reference2Value: Actor) { _reference2[_reference2Index] = _reference2Value; } }; })();
            (actor.value.Health = (Math.max(0, ((actor.value.Health - damage) | 0)) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((target + 1) | 0)))) * BigInt(actor.value.Health))))));
        }
        for (const actor of actors) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt(actor.Health) + BigInt.asIntN(64, (3n * BigInt(actor.Energy))))) + BigInt.asIntN(64, (7n * BigInt(actor.Cooldown))))))));
        }
    }
    console.log(String(checksum));
    return;
}

main();
