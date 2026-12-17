__module__thread = __Module()


class LockType:
    def __init__(self):
        self._held = False

    def acquire(self, blocking=True, timeout=-1):
        if self._held:
            if blocking and timeout < 0:
                raise RuntimeError("deadlock: the lock is held and there are no other threads")
            return False
        self._held = True
        return True

    def release(self):
        if not self._held:
            raise RuntimeError("release unlocked lock")
        self._held = False

    def locked(self):
        return self._held

    def __enter__(self):
        self.acquire()
        return True

    def __exit__(self, et, ev, tb):
        self.release()

    def _at_fork_reinit(self):
        self._held = False


class RLock:
    def __init__(self):
        self._count = 0

    def acquire(self, blocking=True, timeout=-1):
        self._count += 1
        return True

    def release(self):
        if self._count == 0:
            raise RuntimeError("cannot release un-acquired lock")
        self._count -= 1

    def locked(self):
        return self._count > 0

    def _is_owned(self):
        return self._count > 0

    def __enter__(self):
        self.acquire()
        return True

    def __exit__(self, et, ev, tb):
        self.release()

    def _at_fork_reinit(self):
        self._count = 0


def _allocate_lock():
    return LockType()


def _get_ident():
    return 1


def _start_new_thread(function, args, kwargs=None):
    raise RuntimeError("can't start new thread: this runtime is single threaded")


def _thread_exit():
    raise SystemExit()


def _interrupt_main(signum=2):
    raise KeyboardInterrupt()


def _stack_size(size=0):
    return 0


def _daemon_threads_allowed():
    return False


class _local:
    pass


__module__thread.LockType = LockType
__module__thread.lock = LockType
__module__thread.RLock = RLock
__module__thread.allocate_lock = _allocate_lock
__module__thread.allocate = _allocate_lock
__module__thread.get_ident = _get_ident
__module__thread.get_native_id = _get_ident
__module__thread.start_new_thread = _start_new_thread
__module__thread.start_new = _start_new_thread
__module__thread.start_joinable_thread = _start_new_thread
__module__thread.exit = _thread_exit
__module__thread.interrupt_main = _interrupt_main
__module__thread.stack_size = _stack_size
__module__thread.daemon_threads_allowed = _daemon_threads_allowed
__module__thread._local = _local
__module__thread.error = RuntimeError
__module__thread.TIMEOUT_MAX = 9223372036.0
__module__thread._count = _get_ident
