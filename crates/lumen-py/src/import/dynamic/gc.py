__module_gc = __Module()
__module_gc.__state = [True]


def _gc_collect(generation=2):
    return 0


def _gc_enable():
    __module_gc.__state[0] = True


def _gc_disable():
    __module_gc.__state[0] = False


def _gc_isenabled():
    return __module_gc.__state[0]


def _gc_get_count():
    return (0, 0, 0)


def _gc_get_threshold():
    return (700, 10, 10)


def _gc_set_threshold(*args):
    pass


def _gc_get_objects(generation=None):
    return []


def _gc_get_referrers(*objs):
    return []


def _gc_get_referents(*objs):
    return []


def _gc_is_tracked(obj):
    return False


def _gc_get_stats():
    return [{"collections": 0, "collected": 0, "uncollectable": 0}] * 3


__module_gc.collect = _gc_collect
__module_gc.enable = _gc_enable
__module_gc.disable = _gc_disable
__module_gc.isenabled = _gc_isenabled
__module_gc.get_count = _gc_get_count
__module_gc.get_threshold = _gc_get_threshold
__module_gc.set_threshold = _gc_set_threshold
__module_gc.get_objects = _gc_get_objects
__module_gc.get_referrers = _gc_get_referrers
__module_gc.get_referents = _gc_get_referents
__module_gc.is_tracked = _gc_is_tracked
__module_gc.get_stats = _gc_get_stats
__module_gc.garbage = []
__module_gc.callbacks = []


def _gc_is_finalized(obj):
    return False


__module_gc.is_finalized = _gc_is_finalized
