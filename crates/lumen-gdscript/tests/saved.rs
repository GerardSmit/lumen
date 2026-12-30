//! States of runtimes that go on in another one.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_bind::{register_stored, NativeResult, Stored};
use lumen_common::native::Data;
use lumen_gdscript::obj::{alloc, NativeFn, ObjKind};
use lumen_gdscript::{cli, compile, lang, ops, Runtime, Value};

#[lumen_bind::module(name = "game")]
pub mod game {
    /// Something that a host can save.
    #[class]
    pub struct Chest {
        pub items: Vec<String>,
    }

    #[methods]
    impl Chest {
        #[constructor]
        fn new() -> Chest {
            Chest { items: Vec::new() }
        }

        fn put(&mut self, item: String) -> usize {
            self.items.push(item);
            self.items.len()
        }

        fn list(&self) -> String {
            self.items.join(",")
        }
    }

    /// Something that it cannot.
    #[class]
    pub struct Socket {}

    #[methods]
    impl Socket {
        #[constructor]
        fn new() -> Socket {
            Socket {}
        }
    }
}

impl Stored for game::Chest {
    const NAME: &'static str = "game.Chest";

    fn store(&self) -> NativeResult<Data> {
        Ok(Data::List(self.items.iter().cloned().map(Data::Str).collect()))
    }

    fn restore(data: Data) -> NativeResult<Self> {
        let Data::List(all) = data else { return Ok(game::Chest { items: Vec::new() }) };
        let items = all.into_iter().filter_map(|item| if let Data::Str(item) = item { Some(item) } else { None }).collect();
        Ok(game::Chest { items })
    }
}

/// A runtime of this host, and what it prints.
struct Host {
    rt: Runtime,
    out: Rc<RefCell<String>>,
}

impl Host {
    fn new(source: &'static str) -> Host {
        register_stored::<game::Chest>().unwrap();
        let mut rt = Runtime::new();
        let out = Rc::new(RefCell::new(String::new()));
        let write = || {
            let sink = out.clone();
            move |line: &str| {
                let mut o = sink.borrow_mut();
                o.push_str(line);
                o.push('\n');
            }
        };
        rt.output = Box::new(write());
        rt.err_output = Box::new(write());
        rt.loader = Some(Box::new(move |p| (p == "t.gd").then(|| source.to_string())));
        lumen_gdscript::host::install(&mut rt);
        lumen_gdscript::bind::install_globals::<game::Module>(&mut rt);
        lumen_gdscript::bind::enter(&mut rt);
        Host { rt, out }
    }

    /// An instance of the script.
    fn start(&mut self) -> Value {
        lumen_gdscript::bind::enter(&mut self.rt);
        let class = compile::load_script(&mut self.rt, "t.gd").unwrap_or_else(|e| panic!("{e}"));
        let Value::Class(g) = &class else { panic!("not a class") };
        lang::instantiate(&mut self.rt, g, &[]).expect("instantiate")
    }

    /// Call `method` of `obj`, run what it deferred, and give what was printed meanwhile.
    fn call(&mut self, obj: &Value, method: &str) -> String {
        lumen_gdscript::bind::enter(&mut self.rt);
        self.rt.call_method(obj, method, &[]).unwrap_or_else(|e| panic!("{e:?}"));
        cli::run_deferred(&mut self.rt);
        std::mem::take(&mut *self.out.borrow_mut())
    }
}

/// Call `make` in one runtime and save that. Then call `check` there, in one that loads the state, and in one
/// that loads what that one saved: all print the same, which is returned.
#[track_caller]
fn both(source: &'static str) -> String {
    let mut first = Host::new(source);
    let obj = first.start();
    lumen_gdscript::bind::enter(&mut first.rt);
    first.rt.call_method(&obj, "make", &[]).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(std::mem::take(&mut *first.out.borrow_mut()), "", "make prints nothing");
    let state = first.rt.save_state(&[obj.clone()]).unwrap_or_else(|e| panic!("{e}"));

    let mut second = Host::new(source);
    let held = second.rt.restore_state(&state).unwrap_or_else(|e| panic!("{e}"));
    let again = second.rt.save_state(&held).unwrap_or_else(|e| panic!("{e}"));
    let mut third = Host::new(source);
    let held_again = third.rt.restore_state(&again).unwrap_or_else(|e| panic!("{e}"));

    let expected = first.call(&obj, "check");
    assert!(!expected.contains("SCRIPT ERROR"), "{expected}");
    assert_eq!(second.call(&held[0], "check"), expected, "after one load");
    assert_eq!(third.call(&held_again[0], "check"), expected, "after two loads");
    expected
}

#[test]
fn values_of_all_kinds() {
    let printed = both(
        r#"
var values: Array = []
var typed: Array[int] = []
var typed_table: Dictionary[String, float] = {}
var table = {}
var fixed

const NAMES = ["a", "b"]

func make():
    values = [null, true, false, -5, 1.5, "text", &"name", ^"a/b", Vector2(1, 2), Vector2i(3, 4), Vector3(1, 2, 3),
        Vector4(1, 2, 3, 4), Color(0.5, 0.25, 0, 1), Rect2(0, 0, 2, 3), Transform3D(), Basis(), Quaternion()]
    values.append(PackedByteArray([1, 255]))
    values.append(PackedInt32Array([-1, 2]))
    values.append(PackedInt64Array([1 << 40]))
    values.append(PackedFloat32Array([0.5]))
    values.append(PackedFloat64Array([0.1]))
    values.append(PackedStringArray(["x", "x"]))
    values.append(PackedVector2Array([Vector2(1, 1)]))
    values.append(PackedColorArray([Color(1, 0, 0)]))
    typed = [1, 2, 3]
    typed_table = {"one": 1.0}
    var list = [1]
    list.append(list)
    table = {"z": 1, "a": 2, [1, {2: 3}]: "by array", Vector2(1, 1): "by vector", 7: list}
    table["self"] = table
    fixed = NAMES

func check():
    for v in values:
        print(typeof(v), " ", v)
    print(typed, typed.is_typed(), typed_table, typed_table.is_typed())
    print(table.keys().size(), table.keys())
    print(table[[1, {2: 3}]], table[Vector2(1, 1)], table["self"]["self"]["z"])
    var list = table[7]
    print(list.size(), is_same(list, list[1]), is_same(table, table["self"]))
    print(fixed, fixed.is_read_only())
"#,
    );
    assert!(printed.contains("by arrayby vector1"), "{printed}");
    assert!(printed.contains("2truetrue"), "{printed}");
}

#[test]
fn a_long_list_of_nodes() {
    let printed = both(
        r#"
class Link:
    var next
    var n

var head

func make():
    for i in range(200000):
        var link = Link.new()
        link.n = i
        link.next = head
        head = link

func check():
    var sum = 0
    var at = head
    while at != null:
        sum += at.n
        at = at.next
    print(sum)
"#,
    );
    assert_eq!(printed, "19999900000\n");
}

#[test]
fn lambdas_and_callables() {
    let printed = both(
        r#"
var counter
var peek
var bound
var unbound
var method
var builtin
var utility
var made
var made_item
var made_link

class Link:
    var n := 5

class Item extends Link:
    func _init():
        n = 4

func add(a, b = 10):
    return a + b

func make():
    var n = [0]
    var step = 5
    counter = func():
        n[0] += step
        return n[0]
    peek = func(): return n[0]
    counter.call()
    bound = add.bind(1)
    unbound = add.unbind(1)
    method = Callable(self, "add")
    var list = [3, 1, 2]
    builtin = list.sort
    utility = list
    made = RefCounted.new
    made_item = Item.new
    made_link = Link.new

func check():
    print(counter.call(), counter.call(), peek.call())
    print(bound.call(2), unbound.call(1, 99), method.call(1, 2))
    builtin.call()
    print(utility)
    print(made.call() is RefCounted)
    print(made_item.call().n, " ", made_link.call().n)
"#,
    );
    assert_eq!(printed, "101515\n3113\n[1, 2, 3]\ntrue\n4 5\n");
}

#[test]
fn classes_statics_and_instances() {
    let printed = both(
        r#"
class Base:
    extends RefCounted
    static var made := 0
    const KIND = "base"
    var name := ""
    var friend
    var level: int = 1: set = set_level

    func _init(n = ""):
        name = n
        made += 1

    func set_level(v):
        level = v * 2

    func hello():
        return KIND + " " + name

class Derived extends Base:
    class Inner:
        static var seen := []
    var extra := Vector2(1, 2)

    func hello():
        return "derived " + super.hello()

static var total := 0
var a
var b
var kind
var ids = []
enum Mode { OFF, ON }
var mode = Mode.ON

func make():
    a = Base.new("a")
    b = Derived.new("b")
    a.friend = b
    b.friend = a
    a.level = 4
    b.set_meta("tag", [a])
    total = 7
    Derived.Inner.seen.append(a)
    kind = Derived
    ids = [a.get_instance_id(), b.get_instance_id()]

func check():
    print(a.hello(), ", ", b.friend.friend.hello(), ", ", a.level, " ", mode == Mode.ON)
    print(Base.made, " ", total, " ", b is Base, " ", b is Derived, " ", a is Derived)
    print(b.extra, b.get_meta("tag")[0] == a, Derived.Inner.seen[0] == a)
    print(ids[0] == a.get_instance_id(), ids[1] == b.get_instance_id())
    var c = kind.new("c")
    print(c.hello(), " ", Base.made, " ", c.get_instance_id() > ids[1])
"#,
    );
    assert_eq!(
        printed,
        "base a, derived base b, 8 true\n2 7 true true false\n(1.0, 2.0)truetrue\ntruetrue\nderived base c 3 true\n"
    );
}

#[test]
fn signals_and_waiting_functions() {
    let printed = both(
        r#"
signal step(v)
signal done

var log = []
var state

func listen(v, tag):
    log.append(tag + str(v))

func inner():
    var v = await step
    log.append("inner " + str(v))
    return v * 2

func outer(tag):
    var sum = 0
    for i in range(3):
        var list = [i]
        for x in list:
            sum += await inner()
        log.append(tag + str(i) + ":" + str(sum))
    done.emit()
    return sum

func watch():
    await done
    log.append("done")

func make():
    step.connect(listen.bind("bound "))
    step.connect(func(v): log.append("lambda " + str(v)), CONNECT_ONE_SHOT)
    watch()
    state = outer("a")
    step.emit(1)

func check():
    step.emit(2)
    step.emit(3)
    step.emit(4)
    print(log)
    print(step.get_connections().size(), done.get_connections().size())
"#,
    );
    assert!(printed.contains("a2:12"), "{printed}");
    assert!(printed.contains("done"), "{printed}");
}

#[test]
fn a_coroutine_that_is_held_and_awaited_later() {
    let printed = both(
        r#"
signal go(v)

var waiting

func twice():
    var v = await go
    return v * 2

func use():
    var v = await waiting
    print("got ", v)

func make():
    waiting = twice()

func check():
    use()
    go.emit(21)
"#,
    );
    assert_eq!(printed, "got 42\n");
}

#[test]
fn deferred_calls_and_random_numbers() {
    let printed = both(
        r#"
var seen = []

func note(a, b):
    seen.append([a, b])
    print(seen)

func make():
    seed(12345)
    randi()
    note.call_deferred(1, "one")
    call_deferred("note", 2, "two")

func check():
    print(randi(), " ", randi_range(1, 100), " ", randf())
"#,
    );
    assert!(printed.contains("[[1, \"one\"], [2, \"two\"]]"), "{printed}");
}

#[test]
fn objects_of_the_host() {
    let printed = both(
        r#"
var chest
var same

func make():
    chest = Chest()
    chest.put("gold")
    same = [chest, chest]

func check():
    print(chest.put("silver"), " ", same[1].list(), " ", is_same(chest, same[0]))
"#,
    );
    assert_eq!(printed, "2 gold,silver true\n");
}

#[test]
fn what_the_host_holds_and_permanent_values() {
    let source = r#"
var mine

func make():
    mine = [WORLD]

func check():
    print(is_same(mine[0], WORLD), WORLD)
"#;
    let new = |name: &str| {
        let mut host = Host::new(source);
        let world = ops::new_array(vec![Value::str(name)], None);
        host.rt.set_permanent("world", &world);
        host.rt.set_global("WORLD", world);
        host
    };
    let mut first = new("here");
    let obj = first.start();
    assert_eq!(first.call(&obj, "make"), "");
    let held = [obj, Value::Int(3), Value::str("held")];
    let state = first.rt.save_state(&held).unwrap();
    let mut second = new("there");
    let loaded = second.rt.restore_state(&state).unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(matches!(loaded[1], Value::Int(3)));
    assert_eq!(loaded[2].as_text(), Some("held"));
    assert_eq!(second.call(&loaded[0], "check"), "true[\"there\"]\n");

    let mut bare = Host::new(source);
    assert_eq!(
        bare.rt.restore_state(&state).unwrap_err().to_string(),
        "the state needs the permanent value 'world', which this runtime does not have"
    );
}

#[test]
fn what_cannot_be_saved_is_named() {
    let source = r#"
var here

func make():
    here = [1, Socket()]
"#;
    let mut host = Host::new(source);
    let obj = host.start();
    assert_eq!(host.call(&obj, "make"), "");
    assert_eq!(
        host.rt.save_state(&[obj]).unwrap_err().to_string(),
        "cannot save held[0].here[1]: it is an object of the host, which needs `register_stored` or `set_permanent`"
    );

    let mut host = Host::new(source);
    let unknown = NativeFn { f: |_, _| Ok(Value::Nil), name: "unknown".into(), upvals: Vec::new(), arity: None, raw: None, leaf: false };
    let list = ops::new_array(vec![Value::Func(alloc(ObjKind::Native(unknown)))], None);
    assert_eq!(
        host.rt.save_state(&[list]).unwrap_err().to_string(),
        "cannot save held[0][0]: it is a function of the host, which needs `set_permanent`"
    );
}

/// `save()` tries what only the host may do between calls.
fn save(rt: &mut Runtime, _: &[Value]) -> Result<Value, Value> {
    Ok(match rt.save_state(&[]) {
        Ok(_) => Value::str("saved"),
        Err(e) => Value::str(&e.to_string()),
    })
}

#[test]
fn a_script_that_runs_cannot_be_saved() {
    let mut host = Host::new(
        r#"
func make():
    print(save())
"#,
    );
    let native = NativeFn { f: save, name: "save".into(), upvals: Vec::new(), arity: None, raw: None, leaf: false };
    let callable = Value::Func(alloc(ObjKind::Native(native)));
    host.rt.set_global("save", callable);
    let obj = host.start();
    assert_eq!(host.call(&obj, "make"), "a script is running\n");
    host.rt.save_state(&[obj]).unwrap();
}

#[test]
fn a_load_that_fails_changes_nothing() {
    let source = r#"
static var count := 1
var items = []

func make():
    items = [Chest()]
    count = 2

func check():
    count += 1
    print(count, items.size())
"#;
    let mut first = Host::new(source);
    let obj = first.start();
    assert_eq!(first.call(&obj, "make"), "");
    let state = first.rt.save_state(&[obj]).unwrap();

    let mut other = Host::new(source);
    let kept = other.start();
    assert_eq!(other.call(&kept, "check"), "20\n");
    let mut damaged = state.clone();
    *damaged.last_mut().unwrap() ^= 1;
    for bad in [&state[..state.len() - 1], &[], &damaged[..]] {
        assert!(other.rt.restore_state(bad).is_err());
    }
    assert_eq!(other.call(&kept, "check"), "30\n");
    let loaded = other.rt.restore_state(&state).unwrap();
    assert_eq!(other.call(&loaded[0], "check"), "31\n");
}

#[test]
fn keys_are_checked_when_they_are_saved() {
    let source = r#"
var here
var inner

func ring():
    var a = []
    here = [{a: 1}]
    a.append(a)

func deep():
    var a = []
    for i in 2000:
        a = [a]
    here = [{a: 1}]
"#;
    let refused = |method: &str| {
        let mut host = Host::new(source);
        let obj = host.start();
        host.call(&obj, method);
        host.rt.save_state(&[obj]).unwrap_err().to_string()
    };
    assert_eq!(refused("ring"), "cannot save held[0].here[0]: a dictionary key that holds itself");
    assert_eq!(refused("deep"), "cannot save held[0].here[0]: a dictionary key that is too large");
}

#[test]
fn a_key_with_many_parts() {
    let source = r#"
var here = {}
var key = []

func make():
    for i in 70000:
        key.append([i])
    here[key] = "found"

func check():
    print(here[key], len(here), here.keys()[0] == key, key[69999])
"#;
    assert_eq!(both(source), "found1true[69999]\n");
}
