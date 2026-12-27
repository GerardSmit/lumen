import json

values = {"a": [1, -2, 3.0, -0.0], "b": "é\x7f\n"}
print(json.dumps(values, separators=(",", ":")))
print(json.dumps({"a": [1, 2], "b": False}, indent="..", separators=(", ", ": ")).replace("\n", "|"))
print(json.dumps([0, {"x": 1}], indent="").replace("\n", "|"))
