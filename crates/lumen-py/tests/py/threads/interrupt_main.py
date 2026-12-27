import _thread
import signal
import threading
import time


def interrupt(*args):
    t = threading.Thread(target=_thread.interrupt_main, args=args)
    t.start()
    t.join()


try:
    interrupt()
    for _ in range(500):
        time.sleep(0.01)
    print("not interrupted")
except KeyboardInterrupt:
    print("KeyboardInterrupt")

got = []
old = signal.signal(signal.SIGTERM, lambda s, f: got.append((s, threading.current_thread() is threading.main_thread())))
print(old == signal.SIG_DFL)
signal.raise_signal(signal.SIGTERM)
interrupt(signal.SIGTERM)
for _ in range(100):
    if len(got) == 2:
        break
    time.sleep(0.01)
print(got == [(int(signal.SIGTERM), True)] * 2)
print(signal.strsignal(signal.SIGINT).split(":")[0], signal.SIGINT in signal.valid_signals())

signal.signal(signal.SIGTERM, signal.SIG_IGN)
signal.raise_signal(signal.SIGTERM)
print(len(got), signal.getsignal(signal.SIGTERM) == signal.SIG_IGN)
