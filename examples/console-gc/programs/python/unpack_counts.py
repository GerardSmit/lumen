# Unpacking takes no more values than it needs to know that there are too many.
taken = 0


def endless():
    global taken
    while True:
        taken += 1
        yield taken


def unpack(source):
    try:
        a, b = source
        return a + b
    except ValueError as e:
        return str(e).split(" (")[0]


print(unpack(endless()), taken)
print(unpack([1, 2, 3]))
print(unpack((1, 2, 3, 4)))
print(unpack(x for x in (1,)))
print(unpack([1, 2]), unpack("a" + "b"))
first, *rest = (x * x for x in range(4))
print(first, rest)
