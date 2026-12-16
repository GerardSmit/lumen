local function lumen_integrate(body: {x: number, speed: number}): number
    body.x = body.x + body.speed
    return body.x
end

local function lumen_collide(a: {x: number, speed: number}, b: {x: number, speed: number}, dt: number): number
    local speed = a.speed
    a.speed = b.speed
    b.speed = speed
    a.x = a.x + a.speed * dt
    b.x = b.x + b.speed * dt
    return a.x + b.x
end

return lumen_integrate, lumen_collide
