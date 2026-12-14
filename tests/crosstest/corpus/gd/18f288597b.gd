# crosstest: wrong-output on default, eager, jit0, splice (1 program(s) seen)
# origin: file C:\Users\Gerard\AppData\Local\Temp\claude\s\805502866584\scratchpad\crosstest\ord.gd
# config default: (no LUMEN_* variables)
# reference: Godot 4.8.stable.official.6b1d9928d
# lumen: lumen 0.1.3, tree f5345987a18c32a2122d2d0512254a842b355c12 (dirty tree), binary built 2026-12-14T13:38:30
# repro: python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/18f288597b.gd
# expected (reference):
# | [5, 2]
# actual (default, ok):
# | [1, 2]
# | [1, 2]

var g = 1

func f():
	g = 5
	return 2

func main():
	print([g, f()])
