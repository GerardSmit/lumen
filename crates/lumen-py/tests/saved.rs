//! Saved states: a program is run, saved and restored in a new interpreter, and a second program has to print the
//! same in both.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_common::image::saved::Saved;
use lumen_py::bind::Value;
use lumen_py::{Interp, Output};

struct Capture(Rc<RefCell<String>>);

impl Output for Capture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().push_str(&String::from_utf8_lossy(bytes));
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.write_stdout(bytes);
    }
}

fn interpreter() -> (Interp, Rc<RefCell<String>>) {
    let out = Rc::new(RefCell::new(String::new()));
    let mut it = Interp::new();
    it.set_output(Box::new(Capture(out.clone())));
    (it, out)
}

fn on_big_stack(test: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(64 << 20).spawn(test).expect("a thread");
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

fn run(it: &mut Interp, out: &Rc<RefCell<String>>, source: &str) -> String {
    out.borrow_mut().clear();
    let code = it.run_source(source, "test.py");
    it.flush_out();
    let printed = out.borrow().clone();
    assert_eq!(code, 0, "{printed}");
    printed
}

/// Run `setup`, whose module stays as `keep`.
fn prepared(setup: &str) -> (Interp, Rc<RefCell<String>>) {
    let (mut it, out) = interpreter();
    run(&mut it, &out, &format!("{setup}\nimport sys as _sys\n_sys.modules['keep'] = _sys.modules['__main__']\n"));
    (it, out)
}

fn round_trip(setup: &'static str, check: &'static str) {
    on_big_stack(move || {
        let (mut first, first_out) = prepared(setup);
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let check = format!("import keep\n{check}");
        let expected = run(&mut first, &first_out, &check);
        let (mut second, second_out) = interpreter();
        second.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run(&mut second, &second_out, &check), expected);
        assert!(!expected.is_empty());
    });
}

fn refused(setup: &'static str, message: &'static str) {
    on_big_stack(move || {
        let (mut it, _) = prepared(setup);
        let error = it.save_state(&[]).expect_err("saved").to_string();
        assert!(error.contains(message), "{error}");
    });
}

#[test]
fn numbers() {
    round_trip(
        "a = [0, -1, 2**63 - 1, -2**63, 3**200, -(7**99), True, None, ..., NotImplemented]\n\
         f = [1.5, -0.0, float('inf'), 1e-320]\n\
         nan = float('nan')\n\
         c = [1j, -2.5 + 3j]",
        "print(keep.a, keep.f, keep.nan, keep.c, keep.a[4] * keep.a[4])",
    );
}

#[test]
fn strings_and_bytes() {
    round_trip(
        "s = ['', 'x', 'héllo \\U0001F600', '\\udc80', 'long ' * 100]\n\
         b = b'\\x00\\xffabc'\n\
         ba = bytearray(b'grow')\n\
         same = [s[4], s[4], ba, ba]",
        "keep.ba.append(33)\nprint([ascii(x) for x in keep.s], keep.b, keep.same[2], keep.same[0] is keep.same[1])",
    );
}

#[test]
fn containers_keep_cycles_and_order() {
    round_trip(
        "l = [1, 2]; l.append(l)\n\
         d = {'z': 1, 'a': 2, (1, 2): 3, frozenset({1}): 4, 5: [l]}\n\
         d['self'] = d\n\
         del d['a']; d['a'] = 9\n\
         t = (l, d, (1, (2, 3)))\n\
         st = {'b', 'a', 'c'}\n\
         fs = frozenset([frozenset(['x']), 'y'])\n\
         keys = {object(): 'o', int: 'i', len: 'l'}",
        "print(keep.l, list(keep.d), keep.d['self'] is keep.d, keep.d[(1, 2)], keep.d[frozenset({1})])\n\
         print(sorted(keep.st), 'a' in keep.st, frozenset(['x']) in keep.fs, keep.t[0] is keep.l)\n\
         print(keep.keys[int], keep.keys[len], [keep.keys[k] for k in keep.keys])",
    );
}

#[test]
fn a_long_chain_needs_no_stack() {
    round_trip(
        "head = None\nfor i in range(200000):\n    head = [i, head]",
        "n = 0\nat = keep.head\nwhile at:\n    n += at[0]\n    at = at[1]\nprint(n)",
    );
}

#[test]
fn functions_and_closures() {
    round_trip(
        "def make():\n    count = 0\n    def add(n=1, *args, scale=2, **kw):\n        nonlocal count\n        count += n * scale\n        return count\n    def read():\n        return count\n    return add, read\n\
         add, read = make()\nadd(3)\n\
         total = 10\n\
         def bump():\n    global total\n    total += 1\n    return total\n\
         bump.note = 'hi'\n\
         def annotated(x: int, y: str = 'q') -> None:\n    '''Doc.'''",
        "keep.add(); print(keep.read(), keep.add(2, scale=10), keep.read())\n\
         print(keep.bump(), keep.total, keep.bump.note, keep.annotated.__doc__, keep.annotated.__defaults__)\n\
         print(keep.annotated.__annotations__, keep.add.__qualname__, keep.add.__kwdefaults__)",
    );
}

#[test]
fn classes() {
    round_trip(
        "class Meta(type):\n    made = []\n    def __new__(m, name, bases, ns):\n        m.made.append(name)\n        return super().__new__(m, name, bases, ns)\n\
         class A(metaclass=Meta):\n    x = 1\n    def __init__(self):\n        self.v = [1]\n    def hello(self):\n        return 'A' + str(self.v)\n    @classmethod\n    def cm(cls):\n        return cls.__name__\n    @staticmethod\n    def sm():\n        return 'sm'\n    @property\n    def p(self):\n        return self.v[0]\n    @p.setter\n    def p(self, v):\n        self.v[0] = v\n\
         class B(A):\n    def hello(self):\n        return 'B' + super().hello()\n\
         class S:\n    __slots__ = ('a', 'b')\n\
         s = S(); s.a = 5\n\
         b = B()\nbound = b.hello\nappend = b.v.append\n",
        "keep.b.p = 7\nkeep.append(2)\nprint(keep.b.hello(), keep.bound(), keep.b.cm(), keep.B.sm(), keep.b.p)\n\
         print(type(keep.b) is keep.B, isinstance(keep.b, keep.A), [c.__name__ for c in keep.B.__mro__], keep.Meta.made)\n\
         print(keep.s.a, hasattr(keep.s, 'b'), hasattr(keep.s, '__dict__'), sorted(c.__name__ for c in keep.A.__subclasses__()))\n\
         class C(keep.B):\n    pass\n\
         print(C().hello())",
    );
}

#[test]
fn exceptions() {
    round_trip(
        "class Oops(ValueError):\n    pass\n\
         try:\n    try:\n        raise KeyError('k')\n    except KeyError as k:\n        raise Oops('bad', 2) from k\nexcept Oops as e:\n    kept = e\n\
         kept.__traceback__ = None\n\
         kept.__cause__.__traceback__ = None\n\
         kept.add_note('noted')",
        "print(repr(keep.kept), keep.kept.args, repr(keep.kept.__cause__), keep.kept.__notes__)\n\
         try:\n    raise keep.kept\nexcept ValueError as e:\n    print('caught', e)",
    );
}

#[test]
fn generators_suspended_in_the_middle() {
    round_trip(
        "class Ctx:\n    def __init__(self, log):\n        self.log = log\n    def __enter__(self):\n        self.log.append('in')\n    def __exit__(self, *a):\n        self.log.append('out')\n\
         log = []\n\
         def inner():\n    got = yield 1\n    while True:\n        got = yield got\n        if got is None:\n            return 'done'\n\
         def outer():\n    with Ctx(log):\n        try:\n            r = yield from inner()\n            yield r\n        finally:\n            log.append('finally')\n\
         g = outer()\nfirst = next(g)\ng.send('a')\n\
         fresh = outer()\n\
         done = (i for i in range(2))\nlist(done)\n\
         def counter(n):\n    total = 0\n    for i in range(n):\n        total += i\n        yield total\n\
         c = counter(10)\nnext(c); next(c); next(c)\n\
         gx = (x * x for x in [1, 2, 3, 4])\nnext(gx)",
        "print(keep.first, keep.g.send('b'), keep.g.send(None), list(keep.g), keep.log)\n\
         print(next(keep.fresh), list(keep.done), list(keep.c), list(keep.gx))",
    );
}

#[test]
fn coroutines() {
    round_trip(
        "class Pause:\n    def __await__(self):\n        v = yield 'paused'\n        return v\n\
         async def work(a):\n    b = await Pause()\n    return a + b\n\
         running = work(1)\nrunning.send(None)\n\
         fresh = work(10)",
        "def finish(c, v):\n    try:\n        c.send(v)\n    except StopIteration as s:\n        return s.value\n\
         print(finish(keep.running, 2))\n\
         print(keep.fresh.send(None), finish(keep.fresh, 5))",
    );
}

#[test]
fn iterators_in_the_middle() {
    round_trip(
        "l = [1, 2, 3, 4]\n\
         its = [iter(l), iter((1, 2, 3)), iter('abc'), iter(b'xyz'), iter(range(5)), iter({'a': 1, 'b': 2, 'c': 3}),\n\
                enumerate('abc'), zip('ab', 'cd'), map(str, [1, 2, 3]), filter(None, [0, 1, 0, 2]), reversed([1, 2, 3]),\n\
                iter({10, 20, 30}), iter({'k': 1, 'j': 2}.items())]\n\
         seen = [next(i) for i in its]",
        "rest = [list(i) for i in keep.its]\n\
         print(rest[:11], rest[12])\n\
         print(sorted(rest[11] + [keep.seen[11]]))",
    );
}

#[test]
fn standard_library() {
    round_trip(
        "import collections, json, re, dataclasses, enum, functools, itertools, random, datetime\n\
         dq = collections.deque([1, 2, 3], maxlen=4)\n\
         dd = collections.defaultdict(list); dd['a'].append(1)\n\
         od = collections.OrderedDict(b=1, a=2)\n\
         cnt = collections.Counter('hello')\n\
         Point = collections.namedtuple('Point', 'x y'); pt = Point(1, 2)\n\
         pat = re.compile(r'(?P<k>\\w+)=(\\d+)'); match = pat.search('a=1 b=2')\n\
         @dataclasses.dataclass(frozen=True)\nclass D:\n    name: str\n    size: int = 3\n\
         by_d = {D('x'): 'found'}\n\
         class Color(enum.Enum):\n    RED = 1\n    GREEN = 2\n\
         by_color = {Color.RED: 'r', Color.GREEN: 'g'}\n\
         @functools.lru_cache(maxsize=8)\ndef slow(n):\n    return n * 2\nslow(1); slow(1)\n\
         part = functools.partial(int, base=2)\n\
         count = itertools.count(5); next(count)\n\
         rep = itertools.repeat('r', 3); next(rep)\n\
         rng = random.Random(42); rng.random()\n\
         random.seed(7); random.random()\n\
         when = datetime.datetime(2026, 3, 4, 5, 6, 7, tzinfo=datetime.timezone.utc)\n\
         text = json.dumps({'a': [1, 2.5, None]})",
        "import json, datetime, random\n\
         keep.dq.append(4); keep.dq.append(5)\n\
         keep.dd['b'].append(2)\n\
         print(keep.dq, dict(keep.dd), list(keep.od), keep.cnt.most_common(2), keep.pt, keep.pt.y)\n\
         print(keep.match.group('k'), keep.match.span(2), keep.pat.findall('c=3'))\n\
         print(keep.by_d[keep.D('x')], keep.by_color[keep.Color.RED], keep.by_color[keep.Color(2)], keep.Color['RED'])\n\
         print(keep.slow(1), keep.slow.cache_info().hits, keep.part('101'), next(keep.count), list(keep.rep))\n\
         print(keep.rng.random(), random.random(), keep.when.isoformat(), keep.when + datetime.timedelta(days=1))\n\
         print(json.loads(keep.text), json.dumps([1]), keep.json.loads('[2]'))",
    );
}

#[test]
fn modules_of_native_code() {
    round_trip(
        "import math, sys, decimal, contextvars, io, operator, threading\n\
         math.extra = 5\n\
         floor = math.floor\n\
         decimal.getcontext().prec = 7\n\
         q = decimal.Decimal(1) / decimal.Decimal(3)\n\
         var = contextvars.ContextVar('var'); var.set(3)\n\
         buf = io.StringIO(); buf.write('abc')\n\
         get = operator.itemgetter(1)\n\
         out = sys.stdout\n\
         lock = threading.Lock()",
        "import math, decimal, sys\n\
         print(math.extra, keep.floor(2.5), keep.math is math, keep.q, decimal.Decimal(2) / 3, keep.var.get())\n\
         print(keep.buf.getvalue(), keep.get('xy'), keep.out is sys.stdout, keep.lock.acquire(False))",
    );
}

#[test]
fn weak_references_and_identity() {
    round_trip(
        "import weakref\n\
         class O:\n    pass\n\
         o = O()\nr = weakref.ref(o)\n\
         w = weakref.WeakValueDictionary(); w['k'] = o\n\
         ids = [id(o), id(O), id(len)]\n\
         gone = weakref.ref(O())",
        "print(keep.r() is keep.o, keep.w['k'] is keep.o, keep.gone() is None)\n\
         print([id(keep.o), id(keep.O), id(len)] == keep.ids, id(object()) not in keep.ids)\n\
         del keep.o\nprint(keep.r() is None, list(keep.w))",
    );
}

#[test]
fn held_values() {
    on_big_stack(|| {
        let (mut first, _) = interpreter();
        let shared = Value::list(vec![Value::Int(1)]);
        let held = [shared.clone(), Value::tuple(vec![shared, Value::str("two")]), Value::Float(2.5)];
        let state = first.save_state(&held).unwrap_or_else(|e| panic!("{e}"));
        let (mut second, _) = interpreter();
        let back = second.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back.len(), 3);
        let (Value::Obj(list), Some(items)) = (&back[0], back[1].tuple_items()) else { panic!("other values") };
        assert!(matches!(&items[0], Value::Obj(o) if lumen_py::bind::Obj::ptr_eq(o, list)));
        assert_eq!(items[1].as_str(), Some("two"));
        assert!(matches!(back[2], Value::Float(f) if f == 2.5));
    });
}

#[test]
fn permanent_objects_are_named() {
    on_big_stack(|| {
        let (mut first, _) = interpreter();
        let host = Value::list(vec![Value::Int(1)]);
        first.set_permanent("host", &host);
        let state = first.save_state(&[host]).unwrap_or_else(|e| panic!("{e}"));
        let (mut other, _) = interpreter();
        let error = other.restore_state(&state).err().expect("loaded").to_string();
        assert_eq!(error, "the state needs permanent 'host', which this interpreter does not have");
        let theirs = Value::list(Vec::new());
        other.set_permanent("host", &theirs);
        let back = other.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!((&back[0], &theirs), (Value::Obj(a), Value::Obj(b)) if lumen_py::bind::Obj::ptr_eq(a, b)));
    });
}

#[test]
fn what_cannot_be_saved_is_named() {
    refused(
        "here = {'list': [1, 2, open('/dev/null')]}",
        "cannot save sys.modules['__main__'].here['list'][2]: it is a",
    );
    refused(
        "import itertools\nhere = [itertools.chain([1])]",
        "has no way to be saved",
    );
    refused(
        "import sys\nhere = sys._getframe()",
        "has no way to be saved",
    );
    refused(
        "import threading\nhere = threading.Lock(); here.acquire()",
        "it is a lock that is held",
    );
    refused(
        "import zoneinfo\nwith open('/usr/share/zoneinfo/UTC', 'rb') as f:\n    here = zoneinfo.ZoneInfo.from_file(f)\ndel f",
        "it is a time zone read from a file",
    );
    refused(
        "here = memoryview(b'abc')",
        "it is a 'memoryview' object, which has no way to be saved",
    );
}

#[test]
fn the_way_to_a_refused_object() {
    on_big_stack(|| {
        let (mut it, out) = interpreter();
        run(&mut it, &out, "here = {'list': [1, 2, memoryview(b'')]}");
        let error = it.save_state(&[]).expect_err("saved").to_string();
        assert_eq!(
            error,
            "cannot save sys.modules['__main__'].here['list'][2]: it is a 'memoryview' object, which has no way to be saved"
        );
    });
}

#[test]
fn a_load_that_fails_changes_nothing() {
    on_big_stack(|| {
        let (mut first, _) = prepared("import json\nx = 1");
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let (mut second, out) = prepared("y = 2");
        let check = "import sys, keep\nprint(sorted(sys.modules), keep.y)";
        let before = run(&mut second, &out, check);
        for bad in [&state[..state.len() - 1], &state[..10], b"nothing", b""] {
            assert!(second.restore_state(bad).is_err());
        }
        assert_eq!(run(&mut second, &out, check), before);
    });
}

#[test]
fn damaged_bytes_are_refused_without_harm() {
    on_big_stack(|| {
        let (mut first, _) = prepared(
            "class A:\n    def __init__(self):\n        self.d = {(1, 'a'): [1.5, b'x', {2}, 10**30]}\n\
             def g():\n    x = yield 1\n    yield x\n\
             a = A(); s = g(); next(s); i = iter([1, 2])",
        );
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let saved = Saved::parse(&state).expect("a state");
        let (mut second, _) = interpreter();
        saved.try_other_bytes(3000, |state| second.restore_state(state));
    });
}

const HASHED: &str = "import enum, dataclasses, datetime, pathlib, weakref\n\
    probe = hash('probe')\n\
    class Color(enum.Enum):\n    RED = 1\n    GREEN = 2\n\
    @dataclasses.dataclass(frozen=True)\nclass D:\n    name: str\n\
    class Tag:\n    def __init__(self, names):\n        self.names = frozenset(names)\n    def __hash__(self):\n        return hash(self.names)\n    def __eq__(self, other):\n        return self.names == other.names\n\
    words = {'one': 1, ('two', 'three'): 2, frozenset(['four', 'five']): 3, b'six': 4}\n\
    colors = {Color.RED: 'r', (Color.GREEN, 'g'): 'g', D('x'): 'd', frozenset([D('y')]): 'fd'}\n\
    tags = {Tag(['a', 'b']): 't', frozenset([Tag(['c'])]): 'ft'}\n\
    members = {'seven', D('z'), Color.RED}\n\
    day = datetime.date(2026, 1, 2)\npath = pathlib.PurePosixPath('/a/b')\n\
    cached = {day: 'day', path: 'path'}\n\
    refs = weakref.WeakKeyDictionary()\nkey = D('w')\nrefs[key] = 'weak'";

const LOOKED_UP: &str = "import datetime, pathlib\nimport keep\n\
    print(keep.words['one'], keep.words[('two', 'three')], keep.words[frozenset(['five', 'four'])], keep.words[b'six'])\n\
    c, D = keep.Color, keep.D\n\
    print(keep.colors[c.RED], keep.colors[(c.GREEN, 'g')], keep.colors[D('x')], keep.colors[frozenset([D('y')])])\n\
    print(keep.tags[keep.Tag(['b', 'a'])], keep.tags[frozenset([keep.Tag(['c'])])], list(keep.colors.values()))\n\
    print('seven' in keep.members, D('z') in keep.members, c.RED in keep.members)\n\
    print(keep.cached[datetime.date(2026, 1, 2)], keep.cached[pathlib.PurePosixPath('/a/b')], keep.refs[keep.key], keep.refs[D('w')])";

const STATE_FILE: &str = "LUMEN_PY_SAVED_STATE";

#[test]
fn hashes_in_another_process() {
    on_big_stack(|| {
        if let Some(path) = std::env::var_os(STATE_FILE) {
            let state = std::fs::read(path).expect("the state");
            let (mut it, out) = interpreter();
            it.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
            run(&mut it, &out, "import keep\nassert keep.probe != hash('probe'), 'the same seed'");
            print!("{}", run(&mut it, &out, LOOKED_UP));
            return;
        }
        let (mut it, out) = prepared(HASHED);
        let state = it.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let expected = run(&mut it, &out, LOOKED_UP);
        let directory = std::env::temp_dir().join(format!("lumen-py-saved-{}", std::process::id()));
        std::fs::create_dir(&directory).expect("a directory");
        let path = directory.join("state");
        std::fs::write(&path, state).expect("written");
        let child = std::process::Command::new(std::env::current_exe().expect("this program"))
            .args(["--exact", "hashes_in_another_process", "--nocapture"])
            .env(STATE_FILE, &path)
            .output();
        std::fs::remove_file(&path).expect("removed");
        std::fs::remove_dir(&directory).expect("removed");
        let child = child.expect("run");
        let printed = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{printed}{}", String::from_utf8_lossy(&child.stderr));
        assert!(printed.contains(&expected), "{printed}");
    });
}

#[test]
fn a_hash_that_fails_refuses_the_load() {
    on_big_stack(|| {
        let (mut first, _) = prepared(
            "class Once:\n    fail = False\n    def __hash__(self):\n        if Once.fail:\n            raise ValueError('no')\n        return 1\n\
             here = {Once(): 1}\nOnce.fail = True",
        );
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let (mut second, out) = prepared("y = 2");
        let check = "import sys, keep\nprint(sorted(sys.modules), keep.y)";
        let before = run(&mut second, &out, check);
        let error = second.restore_state(&state).err().expect("loaded").to_string();
        assert!(error.contains("__hash__ of a 'Once' object failed: ValueError: no"), "{error}");
        assert_eq!(run(&mut second, &out, check), before);
    });
}

#[test]
fn thread_local_objects() {
    round_trip(
        "import threading\n\
         made = []\n\
         class L(threading.local):\n    def __init__(self, start, step=1):\n        made.append(start)\n        self.v = start\n        self.step = step\n\
         l = L(5, step=2)\nl.v += 10\nl.more = [l]\n\
         plain = threading.local()\nplain.a = 'kept'\n\
         empty = threading.local()",
        "import threading\n\
         print(keep.l.v, keep.l.step, keep.l.more[0] is keep.l, keep.plain.a, sorted(vars(keep.l)), keep.made, vars(keep.empty))\n\
         seen = []\n\
         t = threading.Thread(target=lambda: seen.append((keep.l.v, keep.l.step, hasattr(keep.plain, 'a'))))\n\
         t.start(); t.join()\n\
         print(seen, keep.made, keep.l.v)",
    );
}

#[test]
fn the_main_thread_of_a_loaded_state_is_the_one_that_loads() {
    on_big_stack(|| {
        let (mut first, _) = prepared("import threading\nhere = threading.current_thread()");
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        on_big_stack(move || {
            let (mut second, out) = interpreter();
            second.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
            let printed = run(
                &mut second,
                &out,
                "import threading, keep\n\
                 main = threading.main_thread()\n\
                 print(keep.here is main, threading.current_thread() is main, main.ident == threading.get_ident(), main.is_alive())",
            );
            assert_eq!(printed, "True True True True\n");
        });
    });
}

#[test]
fn csv_dialects_readers_and_writers() {
    round_trip(
        "import csv, io\n\
         csv.register_dialect('pipes', delimiter='|', quoting=csv.QUOTE_ALL, lineterminator=';')\n\
         dialect = csv.get_dialect('excel')\n\
         rows = csv.reader(['a|b', '\"c', 'd\"|e', 'f|g'], 'pipes')\nfirst = next(rows)\n\
         buf = io.StringIO()\nout = csv.writer(buf, escapechar='\\\\', quotechar=None)\nout.writerow(['x,y', 1])",
        "import csv\n\
         print(csv.list_dialects(), keep.dialect.delimiter, repr(keep.dialect.lineterminator), keep.csv.get_dialect('pipes').quoting)\n\
         print(keep.first, list(keep.rows), keep.rows.line_num, keep.rows.dialect.delimiter)\n\
         keep.out.writerow(['a,b', None])\n\
         print(repr(keep.buf.getvalue()), keep.out.dialect.escapechar, keep.out.dialect.quotechar)",
    );
}

#[test]
fn ast_nodes() {
    round_trip(
        "import ast, dataclasses, traceback, inspect\n\
         tree = ast.parse('def f(a, b=1):\\n    return a + b - -a\\n')\n\
         tree.body[0].note = 'mine'\n\
         add = ast.Add()\nsame = [add, add, ast.Load()]\n\
         deep = ast.Constant(value=0)\nfor _ in range(100000):\n    deep = ast.UnaryOp(op=ast.USub(), operand=deep)\n\
         struct_ = __import__('struct').Struct('<HI')",
        "import ast\n\
         print(ast.dump(keep.tree, include_attributes=True), keep.tree.body[0].note)\n\
         print(type(keep.add).__name__, isinstance(keep.add, ast.operator), keep.same[0] is keep.add, keep.same[0] is keep.same[1])\n\
         n, at = 0, keep.deep\n\
         while isinstance(at, ast.UnaryOp):\n    n, at = n + 1, at.operand\n\
         print(n, at.value, keep.struct_.pack(1, 2), keep.struct_.size)\n\
         print(ast.arguments._field_types, ast.Module.__annotations__, ast.Constant._field_types, ast.Load._field_types)\n\
         print(hasattr(ast.expr, '_field_types'), ast.ImportFrom._field_types)\n\
         names = {}\nexec(compile(keep.tree, 'tree', 'exec'), names)\nprint(names['f'](3))",
    );
}

#[test]
fn what_the_interpreter_was_made_with_keeps_its_names() {
    on_big_stack(|| {
        let setup = "import sys, math, builtins\n\
                     out, err, length, sine, version = sys.__stdout__, sys.stderr, len, math.sin, sys.version_info";
        let check = "import sys, math, keep\n\
                     print(sys.__stdout__ is keep.out, sys.stdout is keep.out, sys.__stderr__ is keep.err)\n\
                     print(len is keep.length, math.sin is keep.sine, sys.version_info is keep.version, len('ab'), math.sin(0))";
        let replace = "import sys, math, builtins\n\
                       del sys.__stdout__\nsys.__stderr__ = None\nsys.stdout = sys.stderr\n\
                       builtins.len = lambda x: -1\nmath.sin = lambda x: 'mine'\nsys.version_info = 'old'";
        let (mut it, out) = prepared(setup);
        let state = it.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let expected = run(&mut it, &out, check);
        run(&mut it, &out, replace);
        it.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run(&mut it, &out, check), expected);

        run(&mut it, &out, replace);
        let replaced = "import sys, math, keep\n\
                        print(hasattr(sys, '__stdout__'), sys.__stderr__, sys.stdout is keep.err, sys.version_info)\n\
                        print(len('ab'), math.sin(0), keep.length('ab'), keep.sine(0), keep.out.name)";
        let state = it.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let (mut second, second_out) = interpreter();
        second.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        second_out.borrow_mut().clear();
        assert_eq!(second.run_source(replaced, "test.py"), 0);
        second.flush_out();
        assert_eq!(*second_out.borrow(), "False None True old\n-1 mine 2 0.0 <stdout>\n");
    });
}

#[test]
fn native_types_made_on_first_use() {
    round_trip(
        "import contextvars, decimal, os, sys\n\
         template = type(t'')\n\
         interpolation = type(t'{0}'.interpolations[0])\n\
         template_iterator = type(iter(t''))\n\
         keys = type(contextvars.copy_context().keys())\n\
         localcontext = type(decimal.localcontext())\n\
         hooks = type(sys.get_asyncgen_hooks())\n\
         scan = os.scandir('.'); scandir = type(scan); scan.close(); del scan\n\
         class G[T]:\n    pass\n\
         generic = G.__bases__[0]\n\
         def f[**P, T]():\n    pass\n\
         p, v = f.__type_params__\n\
         args, kwargs, nodefault = type(p.args), type(p.kwargs), type(v.__default__)",
        "import contextvars, decimal, sys, keep\n\
         print(type(t'a') is keep.template, type(t'{1}'.interpolations[0]) is keep.interpolation, type(iter(t'')) is keep.template_iterator)\n\
         print(type(contextvars.copy_context().keys()) is keep.keys, type(decimal.localcontext()) is keep.localcontext)\n\
         print(type(sys.get_asyncgen_hooks()) is keep.hooks, keep.scandir.__name__, keep.generic is keep.G.__bases__[0])\n\
         print(type(keep.p.args) is keep.args, type(keep.p.kwargs) is keep.kwargs, type(keep.v.__default__) is keep.nodefault)",
    );
}

#[test]
fn arrays() {
    round_trip(
        "import array\n\
         a = array.array('i', [1, -2, 3])\n\
         same = [a, a]\n\
         others = [array.array('d', [1.5, -0.0]), array.array('w', 'h\\xe9'), array.array('Q', [2**64 - 1]), array.array('b')]\n\
         class A(array.array):\n    pass\n\
         sub = A('B', b'xy'); sub.note = 'n'",
        "import array\n\
         keep.a.append(4)\n\
         print(keep.same[0], keep.same[1] is keep.a, keep.others, memoryview(keep.a).tolist())\n\
         print(type(keep.sub) is keep.A, isinstance(keep.sub, array.array), keep.sub.tobytes(), keep.sub.note)",
    );
}

#[test]
fn time_zones() {
    round_trip(
        "import datetime, zoneinfo\n\
         z = zoneinfo.ZoneInfo('Europe/Paris')\n\
         same = [z, z]\n\
         alone = zoneinfo.ZoneInfo.no_cache('America/New_York')\n\
         class Z(zoneinfo.ZoneInfo):\n    pass\n\
         sub = Z('Asia/Tokyo')\n\
         when = datetime.datetime(2026, 7, 1, 12, tzinfo=z)",
        "import datetime, zoneinfo, keep\n\
         print(keep.z, repr(keep.alone), keep.sub.key, keep.same[0] is keep.z, keep.same[1] is keep.z)\n\
         print(keep.when.utcoffset(), keep.when.tzname(), keep.when.astimezone(keep.alone).isoformat())\n\
         print(datetime.datetime(2026, 1, 1, tzinfo=keep.sub).isoformat(), isinstance(keep.z, datetime.tzinfo))\n\
         print(zoneinfo.ZoneInfo('Europe/Paris') is keep.z, keep.Z('Asia/Tokyo') is keep.sub)\n\
         print(zoneinfo.ZoneInfo('UTC').utcoffset(keep.when))",
    );
}

#[test]
fn numbers_of_objects_stay_and_are_not_given_twice() {
    round_trip(
        "class A:\n    pass\n\
         a, b = A(), A()\n\
         ids = [id(x) for x in (a, b, A, len, int, ids_of := [])]\n\
         text = repr(a)",
        "print(keep.ids == [id(x) for x in (keep.a, keep.b, keep.A, len, int, keep.ids_of)], repr(keep.a) == keep.text)\n\
         more = [keep.A() for _ in range(5000)]\n\
         print(len({id(x) for x in more} | set(keep.ids)))",
    );
}

/// Interpreters of one thread share what gives objects their numbers.
#[test]
fn what_is_filled_keeps_its_number() {
    round_trip(
        "import sys, random, warnings\ndef numbers():\n    return [id(x) for x in (sys.path, sys.modules, sys.argv, globals(), warnings.filters, random._inst)]\nbefore = numbers()",
        "print(keep.numbers() == keep.before, len(set(keep.before)))",
    );
}

#[test]
fn a_load_leaves_other_interpreters_alone() {
    on_big_stack(|| {
        let setup = "import weakref\n\
            class A:\n    pass\n\
            many = [A() for _ in range(300)]\nids = [id(x) for x in many]\nrefs = [weakref.ref(x) for x in many]";
        let check = "import keep, weakref\n\
            print(keep.ids == [id(x) for x in keep.many], all(r() is x for r, x in zip(keep.refs, keep.many)))\n\
            print(all(weakref.getweakrefs(x) == [r] for r, x in zip(keep.refs, keep.many)), len(set(keep.ids)))";
        let good = "True True\nTrue 300\n";
        let (mut first, first_out) = prepared(setup);
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let (mut other, other_out) = prepared(setup);
        let mut loaded = Vec::new();
        for _ in 0..3 {
            let (mut it, out) = interpreter();
            it.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
            loaded.push((it, out));
        }
        for (it, out) in &mut loaded {
            assert_eq!(run(it, out, check), good);
        }
        assert_eq!(run(&mut first, &first_out, check), good);
        assert_eq!(run(&mut other, &other_out, check), good);
        // One that is loaded can be saved, and take the place of what another one had.
        let state = loaded[1].0.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        first.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        drop(loaded);
        assert_eq!(run(&mut first, &first_out, check), good);
        assert_eq!(run(&mut other, &other_out, check), good);
    });
}

#[test]
fn a_load_that_fails_leaves_numbers_as_they_were() {
    on_big_stack(|| {
        let (mut first, _) = prepared(
            "class Once:\n    fail = False\n    def __hash__(self):\n        if Once.fail:\n            raise ValueError('no')\n        return 1\n\
             ids = [id(len), id(int), id(Once)]\nhere = {Once(): 1}\nOnce.fail = True",
        );
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        let (mut second, out) = prepared("import weakref\nclass A:\n    pass\na = A()\nids = [id(a), id(len), id(int)]\nr = weakref.ref(int)");
        assert!(second.restore_state(&state).is_err());
        let check = "import keep, weakref\nprint(keep.ids == [id(keep.a), id(len), id(int)], weakref.getweakrefs(int) == [keep.r])";
        assert_eq!(run(&mut second, &out, check), "True True\n");
    });
}

#[test]
fn weak_references_keep_their_order_and_hash() {
    round_trip(
        "import weakref\n\
         class A:\n    def __hash__(self):\n        return 77\n\
         a = A()\nseen = []\n\
         r1 = weakref.ref(a, lambda r: seen.append(1))\np = weakref.proxy(a, lambda r: seen.append(2))\nr3 = weakref.ref(a, lambda r: seen.append(3))\n\
         hash(r1)",
        "import weakref, gc\n\
         print([type(r).__name__ for r in weakref.getweakrefs(keep.a)], weakref.getweakrefs(keep.a)[1] is keep.p)\n\
         del keep.a; gc.collect()\n\
         print(keep.seen, hash(keep.r1))\n\
         try:\n    hash(keep.r3)\nexcept TypeError as e:\n    print(e)",
    );
}

#[test]
fn subclasses_of_native_and_permanent_classes() {
    round_trip(
        "import struct\n\
         class E(struct.error):\n    pass\n\
         class D(E):\n    pass",
        "import struct\nprint(struct.error.__subclasses__(), keep.E.__subclasses__(), issubclass(keep.D, struct.error))",
    );
}

#[test]
fn what_scripts_set_on_native_types_and_modules() {
    round_trip(
        "import struct, gc, os, socket, sys\n\
         struct.error.code = 7\nstruct.error.names = ['a']\n\
         gc.disable()\ngc.set_threshold(111, 12, 13)\nsocket.setdefaulttimeout(2.5)\nsys.setswitchinterval(0.25)\n\
         forked = []\nos.register_at_fork(before=lambda: forked.append('b'), after_in_parent=lambda: forked.append('p'))",
        "import struct, gc, os, socket, sys\n\
         print(struct.error.code, struct.error.names, gc.isenabled(), gc.get_threshold(), socket.getdefaulttimeout(), sys.getswitchinterval())\n\
         pid = os.fork()\n\
         if pid == 0:\n    os._exit(0)\n\
         os.waitpid(pid, 0)\nprint(keep.forked)\ngc.enable(); gc.set_threshold(2000, 10, 0); sys.setswitchinterval(0.005)",
    );
}

#[test]
fn keys_that_are_nested_too_deeply_are_named() {
    refused(
        "key = ()\nfor _ in range(1200):\n    key = (key,)\nhere = {}\nhere[key] = 1",
        "a key that is nested too deeply",
    );
    round_trip(
        "key = frozenset()\nfor _ in range(900):\n    key = frozenset([key])\nhere = {key: 1, (key, key): 2}",
        "print(keep.here[keep.key], keep.here[(keep.key, keep.key)])",
    );
}

#[test]
fn a_load_needs_an_interpreter_at_rest() {
    on_big_stack(|| {
        let (mut first, _) = prepared("x = 1");
        let state = first.save_state(&[]).unwrap_or_else(|e| panic!("{e}"));
        // The interpreter stays where it is while a thread runs in it.
        let (mut busy, out) = interpreter();
        run(&mut busy, &out, "import sys, threading\nsys.modules['keep'] = sys.modules['__main__']\ngo = threading.Event()\nt = threading.Thread(target=go.wait, daemon=True)\nt.start()");
        let error = busy.restore_state(&state).err().expect("loaded").to_string();
        assert_eq!(error, "cannot load a state while other threads run");
        run(&mut busy, &out, "import keep\nkeep.go.set(); keep.t.join()");
        busy.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run(&mut busy, &out, "import keep\nprint(keep.x, hasattr(keep, 't'))"), "1 False\n");
    });
}

#[test]
fn a_generator_that_waits_in_a_handler() {
    round_trip(
        "import sys\n\
         def g():\n    try:\n        raise ValueError('first')\n    except ValueError as e:\n        e.__traceback__ = None\n        yield 'waits'\n        yield repr(sys.exception())\n        try:\n            raise KeyError('second')\n        except KeyError as k:\n            yield repr(k.__context__)\n        try:\n            raise\n        except ValueError as again:\n            yield again is e\n\
         s = g()\nfirst = next(s)",
        "import sys\nprint(keep.first, *keep.s, sys.exception())",
    );
}
