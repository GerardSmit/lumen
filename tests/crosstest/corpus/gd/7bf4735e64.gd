# crosstest: crash: >> SCRIPT ERROR at PROG:# on FN(): Attempt to call a non-callable value. on default, eager, jit0, splice (196 program(s) seen)
# origin: file tests/crosstest/corpus/gd/b3a96dbcc7.gd
# config default: (no LUMEN_* variables)
# reference: Godot 4.8.stable.official.6b1d9928d
# lumen: lumen 0.1.3, tree f5345987a18c32a2122d2d0512254a842b355c12 (dirty tree), binary built 2026-12-14T13:38:30
# repro: python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/7bf4735e64.gd
# expected (reference):
# | 
# actual (default, crash):
# | 
# stderr (default): >> SCRIPT ERROR at PROG:# on FN(): Attempt to call a non-callable value.
class K:
	var x = 5

func main():
	for i in range(2):
		var o = K.new()
