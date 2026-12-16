extends Node

static func lumen_integrate(body):
    body.x = body.x + body.speed
    return body.x


static func lumen_collide(a, b, dt: float):
    var speed = a.speed
    a.speed = b.speed
    b.speed = speed
    a.x = a.x + a.speed * dt
    b.x = b.x + b.speed * dt
    return a.x + b.x
