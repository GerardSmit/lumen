// Called by the game loop in check.c. The state lives in the script between frames.
let started = 0;
let x = 0;
let speed = 0;
const limit = 8;
started += 1;

function place(position, velocity) {
    x = position;
    speed = velocity;
    return started;
}

function step(dt) {
    x += speed * dt;
    if (x > limit || x < 0) {
        x = x < 0 ? 0 : limit;
        speed = -speed;
    }
    return x;
}

function say(n) {
    console.log("frame " + n);
    return n;
}

function fail(n) {
    x += n;
    throw new RangeError("lost the player");
}
