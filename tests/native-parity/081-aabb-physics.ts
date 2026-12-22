class Body {
    X: number = 0;

    Y: number = 0;

    Vx: number = 0;

    Vy: number = 0;

    W: number = 0;

    H: number = 0;

    Overlaps(other: { value: Body }): boolean {
        return ((((this.X < Math.fround((other.value.X + other.value.W))) && (other.value.X < Math.fround((this.X + this.W)))) && (this.Y < Math.fround((other.value.Y + other.value.H)))) && (other.value.Y < Math.fround((this.Y + this.H))));
    }

    Integrate(dt: number): void {
        (this.Vy = Math.fround((this.Vy + Math.fround((Math.fround((-Math.fround(9.8))) * dt)))));
        (this.X = Math.fround((this.X + Math.fround((this.Vx * dt)))));
        (this.Y = Math.fround((this.Y + Math.fround((this.Vy * dt)))));
        if ((this.X < Math.fround(0))) {
            (this.X = Math.fround(0));
            (this.Vx = Math.fround((-this.Vx)));
        }
        else {
            if ((Math.fround((this.X + this.W)) > Math.fround(1000))) {
                (this.X = Math.fround((Math.fround(1000) - this.W)));
                (this.Vx = Math.fround((-this.Vx)));
            }
        }
        if ((this.Y < Math.fround(0))) {
            (this.Y = Math.fround(0));
            (this.Vy = Math.fround((Math.fround((-this.Vy)) * Math.fround(0.9))));
        }
        else {
            if ((Math.fround((this.Y + this.H)) > Math.fround(1000))) {
                (this.Y = Math.fround((Math.fround(1000) - this.H)));
                (this.Vy = Math.fround((-this.Vy)));
            }
        }
    }

    cloneValue(): Body { return Object.assign(Object.create(Body.prototype) as Body, { X: this.X, Y: this.Y, Vx: this.Vx, Vy: this.Vy, W: this.W, H: this.H }); }
}

const World: number = Math.fround(1000);

const Count: number = 256;

const Steps: number = 400;

let seed: number = 42;

function RandomFloat(lo: number, hi: number): number {
    (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
    return Math.fround((lo + Math.fround((Math.fround(((Math.fround((hi - lo))) * Math.fround((((seed >>> 8) >>> 0))))) / Math.fround(16777216)))));
}

function main(): void {
    let bodies: (Body)[] = Array.from({ length: Count }, () => new Body());
    for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
        let b: { value: Body } = (() => { const _reference1 = bodies; const _reference1Index = i; return { get value(): Body { return _reference1[_reference1Index]; }, set value(_reference1Value: Body) { _reference1[_reference1Index] = _reference1Value; } }; })();
        (b.value.W = RandomFloat(Math.fround(5), Math.fround(30)));
        (b.value.H = RandomFloat(Math.fround(5), Math.fround(30)));
        (b.value.X = RandomFloat(Math.fround(0), Math.fround((World - b.value.W))));
        (b.value.Y = RandomFloat(Math.fround(0), Math.fround((World - b.value.H))));
        (b.value.Vx = RandomFloat(Math.fround((-Math.fround(50))), Math.fround(50)));
        (b.value.Vy = RandomFloat(Math.fround((-Math.fround(50))), Math.fround(50)));
    }
    const dt: number = Math.fround((Math.fround(1) / Math.fround(60)));
    let contacts: bigint = BigInt(0);
    for (let step: number = 0; (step < Steps); (step = ((step + 1) | 0))) {
        for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
            bodies[i].Integrate(dt);
        }
        for (let i: number = 0; (i < Count); (i = ((i + 1) | 0))) {
            for (let j: number = ((i + 1) | 0); (j < Count); (j = ((j + 1) | 0))) {
                if (bodies[i].Overlaps((bodies[j]).cloneValue())) {
                    ([bodies[i].Vx, bodies[j].Vx] = ([bodies[j].Vx, bodies[i].Vx]).cloneValue());
                    ([bodies[i].Vy, bodies[j].Vy] = ([bodies[j].Vy, bodies[i].Vy]).cloneValue());
                    (contacts = BigInt.asIntN(64, (contacts + 1n)));
                }
            }
        }
    }
    let sx: number = 0;
    let sy: number = 0;
    let energy: number = 0;
    for (const b of bodies) {
        (sx = (sx + b.X));
        (sy = (sy + b.Y));
        (energy = (energy + Math.fround((Math.fround((b.Vx * b.Vx)) + Math.fround((b.Vy * b.Vy))))));
    }
    console.log(String(contacts));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((sx * 1000)))))));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(((sy * 1000)))))));
    console.log(String(BigInt.asIntN(64, BigInt(Math.trunc(energy)))));
    return;
}

main();
