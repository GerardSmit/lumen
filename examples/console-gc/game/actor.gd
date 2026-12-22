extends Node
# Called by the game loop in check.c. The state lives in the script between frames.
var started = 0
var x = 0.0
var speed = 0.0
var limit = 8.0

func main():
    started += 1

func place(position, velocity):
    x = position
    speed = velocity
    return started

func step(dt):
    x += speed * dt
    if x > limit or x < 0:
        x = 0.0 if x < 0 else limit
        speed = -speed
    return x

func say(n):
    print("frame ", int(n))
    return n

func fail(n):
    x += n
    var missing = null
    return missing.position
