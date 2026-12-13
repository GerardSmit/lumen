# t-string syntax errors and the AST of t-strings.
import ast

for src in [
    "t'{x!z}'",
    "t'{x!}'",
    "t'abc' 'd'",
    "'d' t'abc'",
    "t'abc' f'd'",
    "f'd' t'abc'",
    "b'x' t'y'",
    "t'}'",
    "t'{}'",
    "t'",
    "t'''",
]:
    try:
        compile(src, "<s>", "eval")
        print(src, "-> ok")
    except SyntaxError as e:
        print(src, "->", e.msg)

tree = ast.parse('t"a{b!r:>{w}}c" t"d{e=}"', mode="eval")
print(ast.dump(tree.body))
print(ast.unparse(tree))
b, w, e = 1, 5, 2
print(eval(compile(tree, "<ast>", "eval")))
print(ast.dump(ast.parse('t"{x:{y}}"').body[0].value))
