//! The signatures of a module as text: written from its descriptors, read back the same, and
//! named as each host names the module.

use lumen_bind::signature::{self, Module, Type};
use lumen_bind::{Mode, ParamKind};
use lumen_js::embed::JsHost;

#[lumen_bind::module(name = "geo")]
pub mod geo {
    use lumen_bind::Var;

    #[record]
    pub struct Vec2 {
        x: f64,
        #[name("w")]
        width: f64,
    }

    #[enumeration]
    #[derive(Clone, Copy)]
    pub enum Side {
        Left,
        Right = 3,
    }

    #[op]
    pub fn add(a: Vec2, b: Vec2) -> Vec2 {
        Vec2 { x: a.x + b.x, width: a.width + b.width }
    }

    #[op]
    pub fn flip(s: Side, n: Option<i64>) -> Side {
        match (s, n.unwrap_or(1) % 2) {
            (s, 0) => s,
            (Side::Left, _) => Side::Right,
            (Side::Right, _) => Side::Left,
        }
    }

    #[op]
    pub fn bump(v: &mut Var<i32>, names: Vec<String>) -> usize {
        v.0 += 1;
        names.len()
    }

    #[constant(name = "UNIT")]
    const UNIT: f64 = 1.0;
}

#[test]
fn signatures_read_back_as_written() {
    let text = signature::of::<JsHost, geo::Module>();
    let read = Module::parse(&text).expect("the signatures read back");
    assert_eq!(read, Module::of::<JsHost, geo::Module>());
    assert_eq!(read.name_for("js"), "geo");
    assert!(text.contains("\"record\": \"Vec2\""));

    let add = read.function("js", "add").expect("add");
    let Type::Record(v) = &add.ret else { panic!("a record result") };
    assert_eq!(v.fields.iter().map(|f| f.snake.as_str()).collect::<Vec<_>>(), ["x", "w"]);
    assert!(v.fields.iter().all(|f| f.ty == Type::Float(64)));
    assert_eq!(add.params.len(), 2);
    assert_eq!(add.params[1].ty, add.ret);
    assert!(add.params.iter().all(|p| p.kind == ParamKind::PosOnly && p.mode == Mode::Value && !p.optional()));

    let flip = read.function("js", "flip").expect("flip");
    let Type::Enum(side) = &flip.ret else { panic!("an enumeration result") };
    assert_eq!(side.values.iter().map(|v| v.1).collect::<Vec<_>>(), [0, 3]);
    assert!(flip.params[1].optional());
    assert!(matches!(&flip.params[1].ty, Type::Option(t) if matches!(**t, Type::Int(k) if k.bits == 64 && k.signed)));

    let bump = read.function("js", "bump").expect("bump");
    assert_eq!(bump.params[0].mode, Mode::Var);
    assert!(matches!(bump.params[0].ty, Type::Int(k) if k.bits == 32 && k.signed));
    assert_eq!(bump.params[1].ty, Type::List(Box::new(Type::Str)));
    assert!(matches!(bump.ret, Type::Int(k) if k.size && !k.signed));

    assert_eq!(read.constants.len(), 1);
    assert_eq!((read.constants[0].name.as_str(), &read.constants[0].ty), ("UNIT", &Type::Float(64)));
    assert!(read.types.iter().any(|t| matches!(t, Type::Record(r) if r.name == "Vec2")));
    assert!(read.types.iter().any(|t| matches!(t, Type::Enum(e) if e.name == "Side")));
}

#[test]
fn signatures_name_their_module() {
    let text = signature::of::<JsHost, geo::Module>();
    assert!(Module::parse_named("geo", &text, "js").is_ok());
    assert!(Module::parse_named("vecmath", &text, "js").is_err());
    assert!(Module::parse("{\"module\": \"m\", \"functions\": [{\"name\": \"f\", \"result\": {\"record\": \"R\"}}]}").is_err());
    let minimal = Module::parse("{\"module\": \"m\", \"functions\": [{\"name\": \"f\"}]}").expect("defaults fill the rest");
    assert_eq!(minimal.functions[0].ret, Type::Any);
    assert!(minimal.functions[0].params.is_empty());
}
