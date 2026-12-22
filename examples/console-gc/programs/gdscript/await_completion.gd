extends Node
# A finished function resumes who awaits it before the statement after the signal runs.
signal opened(value)
var order = []

func plain(x):
    order.append("plain " + str(await x))

func inner(name):
    var n = await opened
    order.append(name + " inner " + str(n))
    return n + 1

func middle(name):
    var n = await inner(name)
    order.append(name + " middle " + str(n))
    return n * 2

func outer(name):
    var n = await middle(name)
    order.append(name + " outer " + str(n))

func main():
    plain(7)
    order.append("after plain")
    outer("a")
    outer("b")
    order.append("waiting")
    opened.emit(3)
    order.append("emitted")
    for line in order:
        print(line)
