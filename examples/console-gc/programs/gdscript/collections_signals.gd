extends RefCounted

class Worker:
	signal go(value)
	var field = 0
	var log = []

	func run(tag):
		field = tag * 3
		var got = await go
		log.append([tag, field, got])
		print(tag, " ", field, " ", got)

var items = []
var seen = 0

func derive(n):
	var s = 1
	for i in range(n):
		s = (s * 5 + i) % 11
	return s

func fill(count):
	items.clear()
	for i in range(count):
		items.append(derive(i) + i)

func walk():
	var total = 0
	for item in items:
		total += item
		seen += 1
	return total

func test():
	fill(derive(3) + 2)
	print(items.size(), " ", walk(), " ", seen)
	fill(derive(4) + 1)
	print(items.size(), " ", walk(), " ", seen)

	var w1 = Worker.new()
	var w2 = Worker.new()
	@warning_ignore("missing_await")
	w1.run(derive(2))
	@warning_ignore("missing_await")
	w2.run(derive(3))
	print(w1.field, " ", w2.field, " ", w1.log.size(), " ", w2.log.size())
	w2.go.emit(20)
	w1.go.emit(10)
	print(w1.log.size(), " ", w2.log.size(), " ", w1.field, " ", w2.field)
