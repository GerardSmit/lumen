# What a loop, a call or a return leaves in its temporaries has one owner, which gives it back.
class Pair:
    def first(a, b):
        return a


def through_the_class():
    out = []
    for i in range(3):
        out.append(Pair.first(i, [i]))
        out.append(Pair.first(i, i))
    return out


def one(items):
    yield items


def nested(items):
    for i in range(len(items)):
        rest = items[:i] + items[i + 1:]
        for part in one(rest):
            yield (items[i],) + tuple(part)


def rows(items):
    out = []
    for i in range(len(items)):
        rest = [i] + items[i:]
        for part in [[7], [8]]:
            out.append(part)
    return out


def listed(x, key=None):
    return [x]


def pair(a, key=None):
    return [a, key]


def global_calls(words):
    for w in words:
        listed(w)
    pair(1, key=[2])
    return 1


print(through_the_class())
print(list(nested([1, 2, 3])))
print(rows([1, 2, 3]))
print(global_calls(["a", "b", "c", "d"]))
