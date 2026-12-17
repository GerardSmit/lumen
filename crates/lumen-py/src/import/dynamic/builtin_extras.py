
#@ input
def input(prompt=""):
    __write(str(prompt))
    raise EOFError("EOF when reading a line")

#@ exit quit
def exit(code=None):
    raise SystemExit(code)


quit = exit

#@ IOError EnvironmentError
IOError = OSError
EnvironmentError = OSError
