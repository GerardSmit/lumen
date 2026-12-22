# Objects that are awaited through __await__, driven by hand and by nested coroutines.
class Gate:
    def __init__(self, name):
        self.name = name

    def __await__(self):
        got = yield "wait " + self.name
        return got * 2


class Steps:
    def __await__(self):
        return iter(["one", "two"])


async def inner(gate):
    first = await gate
    second = await Gate("inner")
    return first + second


async def outer():
    total = await inner(Gate("outer"))
    print("total", total)
    print("steps", await Steps())
    try:
        await Gate("thrown")
    except ValueError as error:
        print("caught", error)
    try:
        await 3
    except TypeError as error:
        print(error)
    return "done"


task = outer()
print(task.send(None))
print(task.send(5))
print(task.send(7))
print(task.send(None))
print(task.send(None))
try:
    task.throw(ValueError("late"))
except StopIteration as stop:
    print("result", stop.value)
