// Called by the game loop in check.c. The state lives in the script between frames.
interface Actor { x: number; speed: number; }
let started: number = 0;
const actor: Actor = { x: 0, speed: 0 };
const limit: number = 8;
started += 1;

function place(position: number, velocity: number): number {
    actor.x = position;
    actor.speed = velocity;
    return started;
}

function step(dt: number): number {
    actor.x += actor.speed * dt;
    if (actor.x > limit || actor.x < 0) {
        actor.x = actor.x < 0 ? 0 : limit;
        actor.speed = -actor.speed;
    }
    return actor.x;
}

function say(n: number): number {
    console.log(`frame ${n}`);
    return n;
}

function fail(n: number): number {
    actor.x += n;
    throw new RangeError("lost the player");
}
