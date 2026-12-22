# Called by the game loop in check.c. The state lives in the script between frames.
class Actor:
    def __init__(self):
        self.x = 0.0
        self.speed = 0.0


started = 0
actor = Actor()
limit = 8.0
started += 1


def place(position, velocity):
    actor.x = position
    actor.speed = velocity
    return started


def step(dt):
    actor.x += actor.speed * dt
    if actor.x > limit or actor.x < 0:
        actor.x = 0.0 if actor.x < 0 else limit
        actor.speed = -actor.speed
    return actor.x


def say(n):
    print(f"frame {int(n)}")
    return n


def fail(n):
    actor.x += n
    raise ValueError("lost the player")
