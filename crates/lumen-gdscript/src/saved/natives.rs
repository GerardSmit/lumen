//! What a saved state only names, as the runtime that loads it has it too: the functions in Rust and the
//! classes of the engine and of the host.

use lumen_vm::heap::Gc;

use crate::class::class_ref;
use crate::obj::{payload, Obj, ObjKind};
use crate::runtime::Runtime;
use crate::value::{vt, Value};

/// Every function and class that `rt` has before a script runs, by the names states call it. A function can
/// have several names; the first one is what a state is written with.
pub(super) fn built_in(rt: &Runtime) -> Vec<(String, Gc<Obj>)> {
    let mut all = Vec::new();
    for (name, class) in sorted(rt.classes.iter()) {
        all.push((format!("class {name}"), class.clone()));
    }
    for (name, class) in sorted(rt.classes.iter()) {
        // SAFETY: native classes are not mutably borrowed once built.
        let k = unsafe { class_ref(class) };
        for (method, f) in sorted(k.natives.iter()) {
            function(&mut all, format!("function {name}.{method}"), f);
        }
        for (constant, v) in sorted(k.constants.iter()) {
            function(&mut all, format!("constant {name}.{constant}"), v);
        }
        let Some(host) = &k.host else { continue };
        if let Some(f) = &host.ctor {
            function(&mut all, format!("constructor {name}"), f);
        }
        let maps = [
            ("method", &host.methods),
            ("static", &host.statics),
            ("getter", &host.getters),
            ("setter", &host.setters),
            ("operator", &host.protos),
        ];
        for (what, map) in maps {
            for (member, f) in sorted(map.iter()) {
                function(&mut all, format!("{what} {name}.{member}"), f);
            }
        }
    }
    let mut tables: Vec<_> = rt.builtin_methods.iter().collect();
    tables.sort_by_key(|(id, _)| **id);
    for (id, table) in tables {
        let of = vt::NAMES.get(*id as usize).copied().unwrap_or("?");
        for (method, f) in sorted(table.iter()) {
            function(&mut all, format!("method {of}.{method}"), f);
        }
    }
    for (method, f) in sorted(rt.string_statics.iter()) {
        function(&mut all, format!("static String.{method}"), f);
    }
    for module in &rt.modules {
        let name = module.name_for("gdscript");
        let Some(Value::Dict(g)) = rt.get_global(name) else { continue };
        // SAFETY: only inspected.
        let ObjKind::Dict(d) = (unsafe { &payload(&g).kind }) else { continue };
        for e in d.map.iter() {
            let Some(member) = e.key.as_text() else { continue };
            if native_name(&e.val) == Some(member) {
                function(&mut all, format!("function {name}.{member}"), &e.val);
            }
        }
    }
    for (name, &i) in sorted(rt.global_map.iter()) {
        function(&mut all, format!("function {name}"), &rt.globals[i as usize]);
    }
    all
}

fn sorted<'a, K: Ord + 'a, V: 'a>(map: impl Iterator<Item = (&'a K, &'a V)>) -> Vec<(&'a K, &'a V)> {
    let mut all: Vec<_> = map.collect();
    all.sort_by(|a, b| a.0.cmp(b.0));
    all
}

/// The name of the function in Rust that `v` is.
fn native_name(v: &Value) -> Option<&str> {
    let Value::Func(g) = v else { return None };
    // SAFETY: function objects are immutable.
    match unsafe { &payload(g).kind } {
        ObjKind::Native(n) => Some(&n.name),
        _ => None,
    }
}

/// Add `v` to `all` if it is a function in Rust.
fn function(all: &mut Vec<(String, Gc<Obj>)>, name: String, v: &Value) {
    if let (Value::Func(g), Some(_)) = (v, native_name(v)) {
        all.push((name, g.clone()));
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn every_name_is_of_one_function() {
        let mut rt = Runtime::new();
        crate::host::install(&mut rt);
        let all = built_in(&rt);
        let mut names = std::collections::HashMap::new();
        for (name, g) in &all {
            let at = Gc::as_ptr(g) as usize;
            assert_eq!(*names.entry(name.clone()).or_insert(at), at, "{name}");
        }
        assert!(names.len() > 300, "{}", names.len());
    }

    #[test]
    fn a_new_runtime_has_the_same_names() {
        let names = |rt: &Runtime| built_in(rt).into_iter().map(|(name, _)| Rc::<str>::from(name)).collect::<Vec<_>>();
        let (mut a, mut b) = (Runtime::new(), Runtime::new());
        crate::host::install(&mut a);
        crate::host::install(&mut b);
        assert_eq!(names(&a), names(&b));
    }
}
