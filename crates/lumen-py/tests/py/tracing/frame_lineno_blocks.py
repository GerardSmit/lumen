# f_lineno jumps into and out of for / with / try blocks, and the ones CPython refuses.
import sys


def run(func, frm, to):
    first = func.__code__.co_firstlineno
    out = []
    done = []

    def tracer(frame, event, arg):
        if frame.f_code is not func.__code__:
            return None
        if event == "line" and frame.f_lineno == first + frm and not done:
            done.append(True)
            try:
                frame.f_lineno = first + to
            except ValueError as e:
                out.append("ValueError: " + str(e))
        return tracer

    sys.settrace(tracer)
    try:
        func(out)
    except Exception as e:
        out.append(type(e).__name__)
    finally:
        sys.settrace(None)
    print(func.__name__, out, sys.exception())


def out_of_for(out):
    for i in range(3):
        out.append(i)
        out.append("in")
    out.append("after")


def into_for(out):
    out.append("before")
    for i in range(3):
        out.append(i)
    out.append("after")


def out_of_nested_for(out):
    for i in range(2):
        for j in range(2):
            out.append((i, j))
            out.append("in")
    out.append("after")


class CM:
    def __init__(self, out):
        self.out = out

    def __enter__(self):
        self.out.append("enter")

    def __exit__(self, *a):
        self.out.append("exit")


def out_of_with(out):
    with CM(out):
        out.append(1)
        out.append(2)
    out.append("after")


def out_of_try(out):
    try:
        out.append(1)
        out.append(2)
    except ValueError:
        out.append("caught")
    out.append("after")
    raise ValueError


def into_try(out):
    out.append(0)
    try:
        out.append(1)
        raise KeyError
    except KeyError:
        out.append("caught")
    out.append("after")


def out_of_except(out):
    try:
        raise KeyError
    except KeyError:
        out.append("caught")
        out.append("in except")
    out.append("after")


def into_except(out):
    out.append(0)
    try:
        out.append(1)
    except KeyError:
        out.append("caught")
    out.append("after")


def out_of_finally_body(out):
    try:
        out.append(1)
        out.append(2)
    finally:
        out.append("finally")
    out.append("after")


def for_in_try(out):
    try:
        for i in range(3):
            out.append(i)
            out.append("in")
    finally:
        out.append("finally")
    out.append("after")


run(out_of_for, 3, 4)
run(into_for, 1, 3)
run(out_of_nested_for, 4, 5)
run(out_of_with, 3, 4)
run(out_of_try, 3, 6)
run(into_try, 1, 3)
run(out_of_except, 5, 6)
run(into_except, 1, 5)
run(out_of_finally_body, 3, 6)
run(for_in_try, 4, 7)
