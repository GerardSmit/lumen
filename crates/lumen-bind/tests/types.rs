//! Static types, enumerations, records, `Var` / `Out` parameters and indexed properties. The
//! sections "Static types, enumerations and records" of `docs/bind.md` quote this file
//! (`tests/docs_sync.rs` checks it).

use lumen_bind::{
    flags, Class, Enum, EnumSet, Methods, Mode, ModuleItems, NativeError, NativeResult, Out, Role,
    Ty, Var,
};
use lumen_js::embed::JsHost;
use lumen_js::{Completion, Engine};
use lumen_py::Interp;
use paint::Align;

fn new_js() -> Engine {
    let mut engine = Engine::new();
    run_js(
        &mut engine,
        "globalThis.assert = (ok, msg) => { if (!ok) throw new Error(msg || 'assertion failed'); };",
    );
    engine
}

fn run_js(engine: &mut Engine, script: &str) {
    match engine.eval(script, false).expect("the script parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

fn run_py(it: &mut Interp, script: &str) {
    assert_eq!(it.run_source(script, "<types>"), 0);
}

#[lumen_bind::module(name = "paint")]
pub mod paint {
    use super::*;

    #[enumeration(prefix = "ps")]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Align {
        Left,
        #[name("psMiddle")]
        Center,
        Right = 5,
    }

    #[op]
    pub fn successor(a: Align) -> Align {
        match a {
            Align::Left => Align::Center,
            Align::Center => Align::Right,
            Align::Right => Align::Left,
        }
    }

    #[op]
    pub fn complement(s: EnumSet<Align>) -> EnumSet<Align> {
        Align::DESC
            .values
            .iter()
            .filter_map(|(_, n)| Align::from_ordinal(*n))
            .filter(|a| !s.contains(*a))
            .collect()
    }

    #[op]
    pub fn swap(a: &mut Var<i32>, b: &mut Var<i32>) {
        std::mem::swap(&mut a.0, &mut b.0);
    }

    #[op]
    pub fn split(x: f64, whole: &mut Out<i64>, frac: &mut Out<f64>) -> bool {
        whole.0 = x.trunc() as i64;
        frac.0 = x.fract();
        x >= 0.0
    }

    #[op]
    pub fn clamp(v: &mut Var<f64>, lo: f64, hi: f64) -> NativeResult<()> {
        if lo > hi {
            return Err(NativeError::value_error("lo must not exceed hi"));
        }
        v.0 = v.0.clamp(lo, hi);
        Ok(())
    }

    #[constant(name = "LIMIT")]
    const LIMIT: u8 = 9;
}

#[lumen_bind::module(name = "shapes")]
pub mod shapes {

    #[record]
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Rect {
        x: f64,
        y: f64,
        #[name("w")]
        width: f64,
        height: f64,
        label: Option<String>,
    }

    #[op]
    pub fn area(r: Rect) -> f64 {
        r.width * r.height
    }

    #[op]
    pub fn grow(r: Rect, by: f64) -> Rect {
        Rect {
            width: r.width + by,
            height: r.height + by,
            ..r
        }
    }

    #[class]
    pub struct Grid {
        cells: Vec<f64>,
    }

    #[methods]
    impl Grid {
        #[constructor]
        fn new(n: usize) -> Grid {
            Grid {
                cells: vec![0.0; n],
            }
        }

        #[index_getter(default)]
        fn cell(&self, i: usize) -> f64 {
            self.cells.get(i).copied().unwrap_or(0.0)
        }

        #[index_setter]
        fn put(&mut self, i: usize, v: f64) {
            if let Some(c) = self.cells.get_mut(i) {
                *c = v;
            }
        }
    }
}

#[lumen_bind::module(name = "kinds")]
pub mod kinds {
    use super::*;

    #[class]
    #[allow(dead_code)]
    pub struct Item {
        n: i32,
    }

    #[methods]
    impl Item {
        #[constructor]
        fn new(n: i32) -> Item {
            Item { n }
        }
    }

    #[class(extends = Item)]
    pub struct Special {
        base: Item,
    }

    #[methods]
    impl Special {
        #[constructor]
        fn new() -> Special {
            Special {
                base: Item { n: 0 },
            }
        }
    }

    #[record]
    pub struct Point {
        x: f64,
        y: f64,
    }

    #[enumeration]
    #[derive(Clone, Copy)]
    pub enum Color {
        Red,
        Green,
    }

    #[op]
    pub fn maybe(x: Option<f64>) -> Option<String> {
        x.map(|x| x.to_string())
    }

    #[op]
    pub fn rows(xs: Vec<i32>) -> Vec<Vec<f64>> {
        xs.iter().map(|x| vec![f64::from(*x)]).collect()
    }

    #[op]
    pub fn pick(_item: &Item, palette: EnumSet<Color>) -> NativeResult<Color> {
        palette
            .iter()
            .next()
            .ok_or_else(|| NativeError::value_error("empty palette"))
    }

    #[op]
    pub fn origin() -> Point {
        Point { x: 0.0, y: 0.0 }
    }

    #[op]
    pub fn pair(_name: &str, data: &[u8]) -> (bool, i64) {
        (data.is_empty(), data.len() as i64)
    }
}

#[test]
fn descriptors_carry_static_types() {
    let maybe = &kinds::maybe::DESC;
    assert!(matches!((maybe.params[0].ty)(), Ty::Option(Ty::Float(64))));
    assert!(matches!((maybe.ret)(), Ty::Option(Ty::Str)));

    let rows = &kinds::rows::DESC;
    assert!(matches!((rows.params[0].ty)(), Ty::List(Ty::Int(k)) if k.bits == 32 && k.signed));
    assert!(matches!((rows.ret)(), Ty::List(Ty::List(Ty::Float(64)))));

    let pick = &kinds::pick::DESC;
    assert!(matches!((pick.params[0].ty)(), Ty::Class(c) if c.name == "Item"));
    assert!(matches!((pick.params[1].ty)(), Ty::Set(e) if e.name == "Color"));
    assert!(matches!((pick.ret)(), Ty::Enum(e) if e.name == "Color"));

    let origin = &kinds::origin::DESC;
    let Ty::Record(point) = (origin.ret)() else {
        panic!("a record")
    };
    assert_eq!(point.name, "Point");
    assert_eq!(point.fields.len(), 2);
    assert_eq!(point.fields[1].name.snake, "y");
    assert!(matches!((point.fields[1].ty)(), Ty::Float(64)));

    let pair = &kinds::pair::DESC;
    assert!(matches!((pair.params[0].ty)(), Ty::Str));
    assert!(matches!((pair.params[1].ty)(), Ty::Bytes));
    assert!(matches!((pair.ret)(), Ty::Tuple([Ty::Bool, Ty::Int(k)]) if k.bits == 64));

    assert!(matches!((paint::swap::DESC.ret)(), Ty::Void));
    assert_eq!(<kinds::Special as Class>::DESC.base.unwrap().name, "Item");
    assert!(<kinds::Item as Class>::DESC.base.is_none());
    assert!(matches!(<kinds::Item as lumen_bind::Typed>::TY, Ty::Class(c) if c.name == "Item"));
}

#[test]
fn modes_and_optional_out_parameters() {
    let swap = &paint::swap::DESC;
    assert_eq!(swap.params[0].mode, Mode::Var);
    assert_eq!(swap.params[1].mode, Mode::Var);
    assert_eq!((swap.min_pos, swap.max_pos), (2, 2));
    assert!(matches!((swap.params[0].ty)(), Ty::Int(k) if k.bits == 32));

    let split = &paint::split::DESC;
    let modes: Vec<Mode> = split.params.iter().map(|p| p.mode).collect();
    assert_eq!(modes, [Mode::Value, Mode::Out, Mode::Out]);
    assert_eq!((split.min_pos, split.max_pos), (1, 3));
    assert!(matches!((split.params[1].ty)(), Ty::Int(k) if k.bits == 64));
    assert!(matches!((split.params[2].ty)(), Ty::Float(64)));
    assert!(split.params[1].optional() && !split.params[0].optional());
}

#[test]
fn enumerations_and_sets() {
    let desc = Align::DESC;
    assert_eq!(
        desc.values,
        &[("psLeft", 0), ("psMiddle", 1), ("psRight", 5)]
    );
    assert_eq!(desc.name_for("js"), "Align");
    assert!(desc.has(5) && !desc.has(2));
    assert_eq!(Align::from_ordinal(5), Some(Align::Right));
    assert_eq!(Align::from_ordinal(2), None);
    assert_eq!(Align::Right.ordinal(), 5);

    let mut set = EnumSet::<Align>::default();
    assert!(set.is_empty());
    set.insert(Align::Right);
    set.insert(Align::Left);
    assert_eq!(set.bits(), [33, 0, 0, 0]);
    assert!(set.contains(Align::Left) && !set.contains(Align::Center));
    assert_eq!(set.iter().collect::<Vec<_>>(), [Align::Left, Align::Right]);
    set.remove(Align::Left);
    assert_eq!(set, EnumSet::from_iter([Align::Right]));
}

#[test]
fn module_items_list_types_and_constants() {
    let items = ModuleItems::<JsHost>::of::<shapes::Module>();
    assert!(items.types.iter().any(|t| matches!(t, Ty::Record(r) if r.name == "Rect")));
    let items = ModuleItems::<JsHost>::of::<paint::Module>();
    assert!(items.types.iter().any(|t| matches!(t, Ty::Enum(e) if e.name == "Align")));
    assert!(matches!((items.constants[0].ty)(), Ty::Int(k) if k.bits == 8 && !k.signed));
}

#[test]
fn enumerations_and_var_parameters_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<paint::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(paint.successor(0) === 1);
assert(paint.successor(5) === 0);
assert(paint.complement(1) === 34);
try { paint.successor(2); assert(false); } catch (e) {
    assert(e instanceof RangeError && e.message === "2 is not a value of Align");
}
try { paint.complement(8); assert(false); } catch (e) {
    assert(e.message === "3 is not a value of Align");
}
assert(paint.swap(1, 2).join() === "2,1");
assert(paint.clamp(5, 0, 3) === 3);
assert(paint.split(2.5).join() === "true,2,0.5");
assert(paint.split.length === 1);
assert(paint.LIMIT === 9);
"#,
    );
}

#[test]
fn enumerations_and_var_parameters_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<paint::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import paint
assert paint.successor(0) == 1
assert paint.complement(1) == 34
try:
    paint.successor(2)
except ValueError as e:
    assert str(e) == "2 is not a value of Align"
else:
    raise AssertionError
assert paint.swap(1, 2) == (2, 1)
assert paint.clamp(5, 0, 3) == 3.0
assert paint.split(2.5) == (True, 2, 0.5)
assert paint.LIMIT == 9
"#,
    );
}

#[test]
fn records_and_indexed_properties_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<shapes::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(shapes.area({ x: 0, y: 0, w: 3, height: 4 }) === 12);
const r = shapes.grow({ x: 1, y: 2, w: 3, height: 4, label: "a" }, 1);
assert(r.x === 1 && r.w === 4 && r.height === 5 && r.label === "a");
let threw = false;
try { shapes.area({}); } catch (e) { threw = true; }
assert(threw);
const grid = new shapes.Grid(3);
grid.put(1, 4.5);
assert(grid.cell(1) === 4.5);
"#,
    );
}

#[test]
fn indexed_property_accessors_are_flagged_methods() {
    let mut members = Vec::new();
    <shapes::Grid as Methods<JsHost>>::members(&mut members);
    let desc = |name: &str| members.iter().find(|m| m.desc.name == name).unwrap().desc;
    let (cell, put) = (desc("cell"), desc("put"));
    assert!(cell.has(flags::INDEX_GET) && cell.has(flags::INDEX_DEFAULT));
    assert!(!cell.has(flags::INDEX_SET));
    assert!(put.has(flags::INDEX_SET) && !put.has(flags::INDEX_DEFAULT));
    assert!(put.has(flags::MUT_SELF));
    assert_eq!((cell.role, put.role), (Role::Method, Role::Method));
}
