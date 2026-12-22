static var shared: int = 1
static var plain = 2
class Box:
	static var count: int = 1
	var n: int = 1
	var f: float = 2
	var on: bool = false
	var next: Box
	func bump(by):
		n = by
		f = by
		n += 0.75
		return n / 2
class Big extends Box:
	var other: float = 1
func any(v):
	return v
func pick(b: Box, give: bool) -> Box:
	if give:
		return b
	return null
func test():
	var first: Box = Box.new()
	print(first.next == null, " ", first.next != null, " ", not first.next)
	first.next = Box.new()
	first.next.next = Big.new()
	first.next.next.n = 40.9
	var total = 0
	var at: Box = first
	while at != null:
		total += at.n
		at = at.next
	print(total)
	print(pick(first, true).n, " ", pick(first, false) == null)
	print(first.bump(9.5), " ", first.f / 2)
	var o = any(first)
	o.n = 7.5
	o.f = 3
	o.on = 1
	print(o.n / 2, " ", first.f / 2, " ", first.on)
	o["n"] = 6.7
	o.set("f", 5)
	print(first.n, " ", first.f / 2)
	var big: Big = Big.new()
	big.other = any(2)
	any(big).n = 8.8
	big.next = any(big)
	print(big.other / 4, " ", big.n, " ", big.next == big)
	big.next = null
	print(big.next)
	Box.count = 2.9
	Box.count += 1.5
	print(Box.count / 2)
	shared = any(5.5)
	print(shared / 2, " ", plain)
	var held = any(Box)
	held.count = 7.9
	print(any(Box.count) + 1)
