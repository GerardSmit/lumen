# crosstest: lumen-error on default, eager, jit0, splice (2 program(s) seen)
# origin: gen.py seed 3002130 (crosstest.py gen --lang gd --seed 3002130)
# config default: (no LUMEN_* variables)
# reference: Godot 4.8.stable.official.6b1d9928d
# lumen: lumen 0.1.3, tree f5345987a18c32a2122d2d0512254a842b355c12 (dirty tree), binary built 2026-12-14T13:38:30
# repro: python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/9e4611f02c.gd
# expected (reference):
# | 299536
# actual (default, error):
# | <null>
# stderr (default): >> SCRIPT ERROR at PROG:# on FN(): Attempt to call a non-callable value.
# | <null>
# stderr (default): >> SCRIPT ERROR at PROG:# on f#(): Attempt to call a non-callable value.
func out(x):
	print(x)
func nz(x):
	return 1 if x == 0 else x
class K:
	var y
	func _init(x0, y0):
		y = y0
func f73(p74):
	if (p74 <= 0):
		return p74
	var o75 = K.new((p74 if (p74 == 19) else p74), ((p74 % 7) + (-111)))
	var v76 = [(p74 - 1)].map(f73)[0]
	return ((((v76 + ((v76 / nz(7)) if (not (v76 != 757)) else (p74 * p74))) % 1000003) + 1000003) % 1000003)
func main():
	out(f73(96))
