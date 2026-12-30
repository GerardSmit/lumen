//! The functions of the host, by names that are the same in every runtime that is prepared in the same way.

use std::collections::BTreeMap;

use crate::env::{Env, Member, Symbol};
use crate::value::Value;

/// Every function that `env` declares, by the name a script knows it by.
pub(super) fn all(env: &Env) -> BTreeMap<String, Value> {
    let mut all = BTreeMap::new();
    for symbol in env.symbols.values() {
        if let Symbol::Proc(p) = symbol {
            all.insert(p.name.to_string(), p.func.clone());
        }
    }
    for p in env.constructors.values() {
        all.insert(p.name.to_string(), p.func.clone());
    }
    for class in &env.classes {
        for member in class.members.values() {
            match member {
                Member::Method(p) | Member::Static(p) => {
                    all.insert(format!("{}.{}", class.name, p.name), p.func.clone());
                }
                Member::Property(property) => {
                    for (p, what) in [(&property.get, "read"), (&property.set, "write")] {
                        if let Some(p) = p {
                            all.insert(format!("{}.{}:{what}", class.name, p.name), p.func.clone());
                        }
                    }
                }
                Member::Const(..) => {}
            }
        }
    }
    all
}
