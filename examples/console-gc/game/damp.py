def damp(body, factor):
    body.speed = body.speed * factor
    return body.speed


def lumen_collide(a, b, dt):
    speed = a.speed
    a.speed = b.speed
    b.speed = speed
    a.x = a.x + a.speed * dt
    b.x = b.x + b.speed * dt
    return a.x + b.x
