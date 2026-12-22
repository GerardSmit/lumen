-- Called by the game loop in check.c. The state lives in the script between frames.
type Actor = { x: number, speed: number }
local started: number = 0
local actor: Actor = { x = 0, speed = 0 }
local limit: number = 8
started += 1

function place(position: number, velocity: number): number
    actor.x = position
    actor.speed = velocity
    return started
end

function step(dt: number): number
    actor.x += actor.speed * dt
    if actor.x > limit or actor.x < 0 then
        actor.x = if actor.x < 0 then 0 else limit
        actor.speed = -actor.speed
    end
    return actor.x
end

function say(n: number): number
    print(`frame {n}`)
    return n
end

function fail(n: number): number
    actor.x += n
    error("lost the player")
end
