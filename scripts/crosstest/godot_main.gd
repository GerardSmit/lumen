extends SceneTree

# Runs a crosstest program (a RefCounted script with `func main()`, the shape lumen-cli runs) on Godot:
# godot --headless --script godot_main.gd -- prog.gd

func _init():
	var script = load(OS.get_cmdline_user_args()[0])
	if script == null:
		printerr("CROSSTEST ERROR: could not load the program")
		quit(1)
		return
	script.new().main()
	quit()
