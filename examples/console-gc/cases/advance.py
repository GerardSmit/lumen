# The native caller supplies two doubles. Python annotations themselves
# never restrict which arguments can arrive in the hosted interpreter.
def lumen_move(position: float, speed: float) -> float:
    next_position = position + speed
    if next_position >= 256.0:
        return next_position - 256.0
    return next_position


def closed_loop():
    position = 250.5
    frame = 0.0
    while frame < 5.0:
        position = position + 3.0
        if position >= 256.0:
            position = position - 256.0
        frame = frame + 1.0
    return position
