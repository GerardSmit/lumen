# Vendored Godot GDScript test scripts

`parser/`, `analyzer/`, `runtime/`, `utils.notest.gd` and `project.godot` are copied unmodified
from `modules/gdscript/tests/scripts/` of https://github.com/godotengine/godot at commit
`f2547cfeeaad81e43a4537c58ee5b27f2eaa19d7`, under the MIT license in `LICENSE.txt` (Godot's
`LICENSE.txt`). Godot's runner skips `completion/` and `lsp/` (editor tooling), so they are not
vendored. Refresh by copying the directories again; never edit the scripts — fix the engine.
