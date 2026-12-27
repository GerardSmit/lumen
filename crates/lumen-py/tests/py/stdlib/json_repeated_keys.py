import json

source = r'[{"a\nb":1,"c":2},{"a\nb":3,"c":4},{"a\nbc":5,"c":{"key":0}},{"a\nb":6,"c":7}]'
rows = json.loads(source)
keys = [list(row) for row in rows]
assert keys[0][0] is keys[1][0] is keys[3][0]
assert keys[0][1] is keys[2][1]
print([row["c"] for row in rows])
pairs = json.loads(r'[{"k":1,"k":2},{"k":3,"\u006b":4}]', object_pairs_hook=list, parse_int=str)
print(pairs)
try:
    json.loads(r'[{"abc":1},{"abc\q":2}]')
except json.JSONDecodeError as err:
    print(err.pos)
