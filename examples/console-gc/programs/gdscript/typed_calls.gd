func half(n: int) -> int:
	return n / 2
func grow(x: float) -> float:
	return x * 1.5
func flag(b: bool) -> int:
	return 1 if b else 2
func size(s: String) -> int:
	return s.length()
func later(n: int = 4, x: float = n) -> float:
	return n + x
func any(v):
	return v
func test():
	var f = half
	print(f.call(7), " ", f.call(7.9), " ", call("half", -9.5))
	print(grow.call(3) / 2)
	print([flag.call(true), flag.call(0), flag.call(2.5)])
	print(size.call("four"), " ", size.call(&"names"))
	print([8.0, 6.0].map(half), " ", [1, 2].map(grow))
	print(later.call(), " ", later.call(2.0), " ", later.call(2.0, 3))
	print(half(any(5.5)))
	var i: int = any(6.5)
	var x: float = any(3)
	var b: bool = any(1)
	print(i / 2, " ", x / 2, " ", b)
	var lam = func(n: int): return n / 2
	print(lam.call(5.0))
