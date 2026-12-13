//! Type-level generics against the installed framework: instantiation, canonical forms,
//! variance, constraints, implementation lookup. Skipped without a .NET shared framework.

use std::path::Path;

use lumen_cil::generics::{GenericArgs, Variance};
use lumen_cil::metadata::resolve::framework_dir;
use lumen_cil::metadata::Universe;
use lumen_cil::types::{Prim, TypeId, TypeSystem};

fn system() -> Option<TypeSystem> {
    let dir = framework_dir(Path::new("app.dll"))?;
    let mut u = Universe::new();
    u.add_search_dir(dir);
    Some(TypeSystem::new(u))
}

fn generic(ts: &mut TypeSystem, ns: &str, name: &str) -> TypeId {
    ts.type_named(ns, name).unwrap_or_else(|| panic!("{ns}.{name} not found"))
}

#[test]
fn instantiations_are_distinct_and_cached() {
    let Some(mut ts) = system() else { return };
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    let int = ts.prim_type(Prim::I4).unwrap();
    let long = ts.prim_type(Prim::I8).unwrap();
    let a = ts.instantiate_type(list, &[int]).unwrap();
    let b = ts.instantiate_type(list, &[int]).unwrap();
    let c = ts.instantiate_type(list, &[long]).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(ts.ty(a).generic_def, Some(list));
    assert_eq!(ts.ty(a).generic_args, vec![int]);
    assert_eq!(ts.ty(a).methods.len(), ts.ty(list).methods.len());
    assert!(ts.instantiate_type(list, &[int, long]).is_err());
}

#[test]
fn statics_belong_to_the_instantiation() {
    let Some(mut ts) = system() else { return };
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    let int = ts.prim_type(Prim::I4).unwrap();
    let string = generic(&mut ts, "System", "String");
    let a = ts.instantiate_type(list, &[int]).unwrap();
    let b = ts.instantiate_type(list, &[string]).unwrap();
    let static_field = |ts: &TypeSystem, t: TypeId| ts.ty(t).fields.iter().copied().find(|&f| ts.field(f).is_static());
    let (fa, fb) = (static_field(&ts, a).unwrap(), static_field(&ts, b).unwrap());
    assert_ne!(fa, fb);
    assert_eq!(ts.field(fa).owner, a);
    assert_eq!(ts.field(fb).owner, b);
    assert_eq!(ts.generics.field_def(fa), ts.generics.field_def(fb));
}

#[test]
fn reference_arguments_share_one_canonical_form() {
    let Some(mut ts) = system() else { return };
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    let string = generic(&mut ts, "System", "String");
    let object = generic(&mut ts, "System", "Object");
    let int = ts.prim_type(Prim::I4).unwrap();
    let canon = ts.canon_type().unwrap();
    let ls = ts.instantiate_type(list, &[string]).unwrap();
    let lo = ts.instantiate_type(list, &[object]).unwrap();
    let li = ts.instantiate_type(list, &[int]).unwrap();
    assert_eq!(ts.canonical(ls), ts.canonical(lo));
    let shared = ts.instantiate_type(list, &[canon]).unwrap();
    assert!(ts.contains_canon(shared));
    assert!(!ts.contains_canon(li));
    assert!(!ts.contains_canon(ls));
    assert_eq!(ts.canonical(ls), canon);
    assert_eq!(ts.canonical(int), int);
    assert!(!ts.contains_canon(li));

    let kvp = generic(&mut ts, "System.Collections.Generic", "KeyValuePair`2");
    let s_i = ts.instantiate_type(kvp, &[string, int]).unwrap();
    let o_i = ts.instantiate_type(kvp, &[object, int]).unwrap();
    assert_eq!(ts.canonical(s_i), ts.canonical(o_i));
    assert_ne!(ts.canonical(s_i), s_i);
}

#[test]
fn method_instantiations_keep_their_context() {
    let Some(mut ts) = system() else { return };
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    let int = ts.prim_type(Prim::I4).unwrap();
    let string = generic(&mut ts, "System", "String");
    let li = ts.instantiate_type(list, &[int]).unwrap();
    let convert = ts.ty(li).methods.iter().copied().find(|&m| &*ts.method(m).name == "ConvertAll").unwrap();
    let m = ts.instantiate_method(convert, &[string]).unwrap();
    let mi = ts.generics.method_inst(m).unwrap().clone();
    assert_eq!(mi.args, GenericArgs { class: vec![int], method: vec![string] });
    assert_eq!(ts.method(m).owner, li);
    assert_eq!(ts.instantiate_method(convert, &[string]).unwrap(), m);
    assert!(ts.instantiate_method(convert, &[string, int]).is_err());
}

#[test]
fn variance_follows_the_declaration() {
    let Some(mut ts) = system() else { return };
    let enumerable = generic(&mut ts, "System.Collections.Generic", "IEnumerable`1");
    let comparer = generic(&mut ts, "System.Collections.Generic", "IComparer`1");
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    assert_eq!(ts.variance_of(enumerable), vec![Variance::Covariant]);
    assert_eq!(ts.variance_of(comparer), vec![Variance::Contravariant]);
    assert_eq!(ts.variance_of(list), vec![Variance::Invariant]);

    let string = generic(&mut ts, "System", "String");
    let object = generic(&mut ts, "System", "Object");
    let int = ts.prim_type(Prim::I4).unwrap();
    let es = ts.instantiate_type(enumerable, &[string]).unwrap();
    let eo = ts.instantiate_type(enumerable, &[object]).unwrap();
    let ei = ts.instantiate_type(enumerable, &[int]).unwrap();
    assert!(ts.is_assignable(es, eo));
    assert!(!ts.is_assignable(eo, es));
    assert!(!ts.is_assignable(ei, eo));
    let cs = ts.instantiate_type(comparer, &[string]).unwrap();
    let co = ts.instantiate_type(comparer, &[object]).unwrap();
    assert!(ts.is_assignable(co, cs));
    assert!(!ts.is_assignable(cs, co));

    let ls = {
        let l = ts.instantiate_type(list, &[string]).unwrap();
        l
    };
    assert!(ts.is_assignable(ls, eo), "List<string> implements IEnumerable<object> through covariance");
    assert!(ts.is_assignable(ls, es));
}

#[test]
fn constraints_are_checked() {
    let Some(mut ts) = system() else { return };
    let nullable = generic(&mut ts, "System", "Nullable`1");
    let int = ts.prim_type(Prim::I4).unwrap();
    let string = generic(&mut ts, "System", "String");
    assert!(ts.check_constraints(nullable, &[int]).is_ok());
    assert!(ts.check_constraints(nullable, &[string]).is_err());
    let nullable_int = ts.instantiate_type(nullable, &[int]).unwrap();
    assert!(ts.check_constraints(nullable, &[nullable_int]).is_err());

    let number = generic(&mut ts, "System.Numerics", "INumber`1");
    assert!(ts.check_constraints(number, &[int]).is_ok());
    assert!(ts.check_constraints(number, &[string]).is_err());
}

#[test]
fn static_abstract_members_resolve_to_the_implementing_type() {
    let Some(mut ts) = system() else { return };
    let int = ts.prim_type(Prim::I4).unwrap();
    let add = generic(&mut ts, "System.Numerics", "IAdditionOperators`3");
    let add_int = ts.instantiate_type(add, &[int, int, int]).unwrap();
    let decl = ts.ty(add_int).methods.iter().copied().find(|&m| &*ts.method(m).name == "op_Addition").unwrap();
    let imp = ts.resolve_implementation(int, decl).expect("Int32 implements op_Addition");
    assert_eq!(ts.method(imp).owner, int);
    assert_ne!(imp, decl);
    assert!(ts.method(imp).is_static());
}

#[test]
fn instantiations_get_vtables_and_interface_maps() {
    let Some(mut ts) = system() else { return };
    let list = generic(&mut ts, "System.Collections.Generic", "List`1");
    let ilist = generic(&mut ts, "System.Collections.Generic", "IList`1");
    let int = ts.prim_type(Prim::I4).unwrap();
    let li = ts.instantiate_type(list, &[int]).unwrap();
    let ili = ts.instantiate_type(ilist, &[int]).unwrap();
    ts.ensure_dispatch(li).unwrap();
    assert!(ts.ty(li).obj.all_interfaces.borrow().contains(&ili));
    assert!(ts.ty(li).interface_map.iter().any(|(i, m)| *i == ili && !m.is_empty()));
    let add = ts.ty(ili).methods.iter().copied().find(|&m| &*ts.method(m).name == "Insert").unwrap();
    ts.ensure_dispatch(ili).unwrap();
    let target = ts.virtual_target(li, add).unwrap();
    assert_eq!(ts.ty(ts.method(target).owner).id, li);
    assert_eq!(&*ts.method(target).name, "Insert");
}
