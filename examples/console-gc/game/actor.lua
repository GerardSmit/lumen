-- Called by the game loop in check.c. The state lives in the script between frames.
local started = 0
local actor = { x = 0, speed = 0 }
local limit = 8
started = started + 1

function place(position, velocity)
    actor.x = position
    actor.speed = velocity
    return started
end

function step(dt)
    actor.x = actor.x + actor.speed * dt
    if actor.x > limit or actor.x < 0 then
        actor.x = actor.x < 0 and 0 or limit
        actor.speed = -actor.speed
    end
    return actor.x
end

function say(n)
    print("frame " .. n)
    return n
end

function fail(n)
    actor.x = actor.x + n
    error("lost the player")
end
