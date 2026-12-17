def derive(n):
    s = 1
    for i in range(n):
        s = (s * 7 + i) % 13
    return s


def fetch(items, index):
    return items[index]


def outer(items, index):
    try:
        return fetch(items, index)
    except IndexError as error:
        return "caught " + type(error).__name__


def count(items):
    return len(items)


def run(sep):
    text = sep.join([str(derive(i)) for i in range(6)])
    parts = text.split(sep)
    scaled = []
    for i in range(len(parts)):
        scaled.append(int(parts[i]) * (i + 1))
        if i % 2:
            scaled[-1] -= 1
    print(len(parts), scaled)
    print(outer(scaled, len(scaled)))
    print(outer(scaled, -2))
    print(outer(scaled, derive(3)))
    return parts


first = run(",")
second = run(";" if derive(4) % 2 else "|")
print(count(first), count(second))

len = lambda items: -1
print(count(first), count(second))
print(outer([1, 2], 5))
