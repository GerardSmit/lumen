extends Node

static func lumen_move(position: float, speed: float) -> float:
    var next: float = position + speed
    if next >= 256.0:
        return next - 256.0
    return next
