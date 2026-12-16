export function drive(body, acceleration, dt) {
    body.speed = body.speed + acceleration * dt;
    body.x = body.x + body.speed * dt;
    if (body.x > body.limit) {
        body.x = body.limit;
        body.speed = -body.speed;
    }
    return body.x;
}

// Equal masses exchange velocity. Then integrate the rest of the frame.
export function lumen_collide(a, b, dt) {
    const speed = a.speed;
    a.speed = b.speed;
    b.speed = speed;
    a.x = a.x + a.speed * dt;
    b.x = b.x + b.speed * dt;
    return a.x + b.x;
}
