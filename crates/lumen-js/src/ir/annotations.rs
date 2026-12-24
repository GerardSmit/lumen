//! What the type annotations of a source say about the variables of its functions.
//!
//! Nothing checks them when the program runs, so they are only what is expected of a variable.

use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_vm::ir::Type;

use crate::ast::{FnSource, Function};
use crate::fasthash::FastMap;
use crate::srctext::Src;
use crate::typescript::{side_table_for, SideTable};
#[cfg(feature = "typed")]
use crate::typescript::{type_table, TKind, TypeTable};

pub(super) struct Annotations {
    /// The parsed text, whose offsets both tables use.
    text: Rc<str>,
    written: Rc<SideTable>,
    /// Knows aliases, and variables whose type follows from another annotation.
    #[cfg(feature = "typed")]
    checked: Option<Rc<TypeTable>>,
}

impl Annotations {
    /// The annotations of a text that was just parsed, when it has any.
    pub fn of(text: &Rc<str>) -> Option<Self> {
        Some(Self {
            text: text.clone(),
            written: side_table_for(text)?,
            #[cfg(feature = "typed")]
            checked: type_table(text),
        })
    }

    /// The types of the parameters and variables of `f` by name, whose signature is that of `signed`: the
    /// class for a constructor. A name with several types has none.
    pub fn variables(&self, f: &Function, signed: &FnSource) -> FastMap<String, Type> {
        let (Some((from, to)), Some((start, _))) = (self.range(&f.source), self.range(signed)) else { return FastMap::default() };
        let mut found: BTreeMap<u32, Option<Type>> = BTreeMap::new();
        #[cfg(feature = "typed")]
        if let Some(types) = self.checked.as_ref().and_then(|t| t.fn_at(start)) {
            found.extend(types.locals.iter().map(|(at, kind)| (*at, checked_type(kind))));
        }
        let params = self.written.fn_at(start).into_iter().flat_map(|signature| &signature.params)
            .map(|p| (p.at, p.ty.filter(|_| !p.rest && (!p.optional || p.has_default))));
        let locals = self.written.vars.iter().filter(|(at, _)| (from..to).contains(at)).map(|(at, ty)| (*at, Some(*ty)));
        for (at, ty) in params.chain(locals) {
            let ty = ty.and_then(|ty| written_type(self.written.ty(ty)));
            let known = found.entry(at).or_insert(ty);
            if ty.is_some() { *known = ty; }
        }
        let mut names: FastMap<String, Option<Type>> = FastMap::default();
        for (at, ty) in found {
            let Some(name) = self.name(at) else { continue };
            let known = names.entry(name.to_string()).or_insert(ty);
            if *known != ty { *known = None; }
        }
        names.into_iter().filter_map(|(name, ty)| Some((name, ty?))).collect()
    }

    fn range(&self, source: &FnSource) -> Option<(u32, u32)> {
        match source {
            FnSource::Range { src: Src::Flat(text), start, end } if Rc::ptr_eq(text, &self.text) => Some((*start, *end)),
            _ => None,
        }
    }

    /// The identifier at an offset.
    fn name(&self, at: u32) -> Option<&str> {
        let rest = self.text.get(at as usize..)?;
        let end = rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$'))).unwrap_or(rest.len());
        Some(&rest[..end]).filter(|name| !name.is_empty())
    }
}

/// The type of an annotation that names one.
fn written_type(ty: &str) -> Option<Type> {
    match ty.trim() {
        "number" => Some(Type::Num),
        "boolean" => Some(Type::Bool),
        "string" => Some(Type::Text),
        _ => None,
    }
}

#[cfg(feature = "typed")]
fn checked_type(kind: &TKind) -> Option<Type> {
    match kind {
        TKind::Num => Some(Type::Num),
        TKind::Bool => Some(Type::Bool),
        TKind::Str => Some(Type::Text),
        _ => None,
    }
}

#[cfg(all(test, feature = "aot-dynamic"))]
mod tests {
    use lumen_vm::ir::{Intrinsic, Module, Op, Type};

    fn program(path: &str, source: &str, module: bool) -> Module {
        super::super::build(&[(path.to_string(), source.to_string())], module, &|_| false).unwrap()
    }

    /// The functions that expect types, and those types in the order of the code.
    fn expected(path: &str, source: &str, module: bool) -> Vec<(String, Vec<Type>)> {
        let functions = program(path, source, module).functions;
        functions.into_iter().filter(|f| !f.expects.is_empty())
            .map(|f| (f.name, f.expects.iter().map(|e| e.ty).collect())).collect()
    }

    const SOURCE: &str = "\
type Id = string;
const note: string = 'é';
function area(w: number, h: number, label: string, big?: boolean, scale: number = 2, ...rest: number[]) {
  const twice: number = w * 2;
  let later: number;
  later = h;
  return [twice, later, label, big, scale, rest];
}
function odd(a: any, b: number | string, c: Id, d: Map<string, number>) { return [a, b, c, d]; }
console.log(note, area(1, 2, 'x'), odd(1, 2, 'y', new Map()));
";

    #[test]
    fn annotations_arrive_as_expected_types_and_never_as_promised_ones() {
        let mut want = vec![("area".to_string(), vec![Type::Num, Type::Num, Type::Text, Type::Num, Type::Num])];
        // Only the checker knows what an alias stands for.
        if cfg!(feature = "typed") { want.push(("odd".to_string(), vec![Type::Text])); }
        for module in [true, false] {
            assert_eq!(expected("input.ts", SOURCE, module), want);
            assert!(program("input.ts", SOURCE, module).functions.iter().all(|f| f.param_types.is_empty()));
        }
    }

    #[test]
    fn methods_and_constructors_have_annotations_too() {
        let source = "class P { x; constructor(x: number) { this.x = x; } add(y: number, who: string) { return this.x + y + who; } }\n\
                      console.log(new P(1).add(2, 'a'));\n";
        let found: Vec<Vec<Type>> = expected("input.ts", source, true).into_iter().map(|(_, types)| types).collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&vec![Type::Num]) && found.contains(&vec![Type::Num, Type::Text]), "{found:?}");
    }

    #[test]
    fn a_source_without_annotations_expects_nothing() {
        let source = "function area(w, h) { return w * h; }\nconsole.log(area(1, 2));\n";
        for path in ["input.js", "input.ts"] { assert!(expected(path, source, true).is_empty(), "{path}"); }
    }

    #[test]
    fn annotated_parameters_of_an_unknown_caller_are_tested_once() {
        let source = "function label(a: number, b: number, end: string) { return (a + b) * a + end; }\nconsole.log(label);\n";
        let mut m = program("input.ts", source, true);
        m.prepare().unwrap();
        m.declare();
        let label = m.functions.iter().find(|f| f.name == "label").unwrap();
        assert_eq!(label.code.iter().filter(|i| matches!(i.op, Op::Library { id: Intrinsic::TagOf, .. })).count(), 2);
    }
}
