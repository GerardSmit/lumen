//! Native functions that no realm has from the start: those which the code in Rust makes for its own use while a
//! script runs. A state has them by name.

use lumen_common::fasthash::FastMap;

use crate::builtins::{self, disposable, promise, proxy};
use crate::value::{Callable, Gc, NativeFn, Value};

const NAMED: [(&str, NativeFn); 32] = [
    ("adisp_react_fulfil", disposable::adisp_react_fulfil),
    ("adisp_react_reject", disposable::adisp_react_reject),
    ("async_gen_react_fulfil", builtins::async_gen_react_fulfil),
    ("async_gen_react_reject", builtins::async_gen_react_reject),
    ("async_gen_return_fulfil", builtins::async_gen_return_fulfil),
    ("async_gen_return_reject", builtins::async_gen_return_reject),
    ("capability_executor", builtins::capability_executor),
    ("close_rejected", builtins::close_rejected),
    ("dec_add_initializer", crate::eval::dec_add_initializer),
    ("dispose_settle_fulfil", builtins::dispose_settle_fulfil),
    ("dispose_settle_reject", builtins::dispose_settle_reject),
    ("ds_sync_dispose_wrapper", disposable::ds_sync_dispose_wrapper),
    ("dynamic_import_fulfil", crate::modules::dynamic_import_fulfil),
    ("dynamic_import_reject", crate::modules::dynamic_import_reject),
    ("flat_append", builtins::flat_append),
    ("import_meta_resolve", crate::modules::import_meta_resolve),
    ("pf_catch_finally", builtins::pf_catch_finally),
    ("pf_return", builtins::pf_return),
    ("pf_then_finally", builtins::pf_then_finally),
    ("pf_throw", builtins::pf_throw),
    ("promise_all_element", builtins::promise_all_element),
    ("promise_any_reject", builtins::promise_any_reject),
    ("promise_comb_element", promise::promise_comb_element),
    ("promise_keyed_element", builtins::promise_keyed_element),
    ("promise_keyed_settle_f", builtins::promise_keyed_settle_f),
    ("promise_keyed_settle_r", builtins::promise_keyed_settle_r),
    ("promise_settled_fulfill", builtins::promise_settled_fulfill),
    ("promise_settled_reject", builtins::promise_settled_reject),
    ("proxy_uncallable", builtins::proxy_uncallable),
    ("return_this", builtins::return_this),
    ("revoke_proxy", proxy::revoke_proxy),
    ("set_parent", crate::ir::runtime::set_parent),
];

/// Expressions whose values have the natives that are closures inside of others.
const SAMPLES: &[&str] = &[
    "Iterator.concat([])",
    "Iterator.zip([[]])",
    "Iterator.from({ next() {} })",
    "new Intl.Collator().compare",
    "new Intl.NumberFormat().format",
    "new Intl.DateTimeFormat().format",
    "new Intl.Segmenter().segment('a')",
];

/// The natives by name and by the address of their code.
#[derive(Default)]
pub(super) struct Internal {
    names: FastMap<usize, String>,
    codes: FastMap<String, usize>,
}

impl Internal {
    /// All of them. `i` is a realm of its own, and `known` tells of the natives that it has from the start.
    pub fn all(engine: &mut crate::Engine, known: impl Fn(usize) -> bool) -> Internal {
        let mut all = Internal::default();
        for (name, f) in NAMED {
            all.add(name.to_owned(), f as usize);
        }
        for sample in SAMPLES {
            let Ok(Ok(Value::Obj(g))) = engine.eval_value(sample) else { continue };
            let mut found = vec![((*sample).to_owned(), g)];
            for at in 0.. {
                let Some((name, g)) = found.get(at).cloned() else { break };
                engine.interp.materialize(&g);
                let object = g.borrow();
                let mut meet = |v: &Value, name: String| {
                    if let Value::Obj(g) = v {
                        if !matches!(g.borrow().call, Callable::Native(f) if known(f as usize)) && !found.iter().any(|(_, seen)| Gc::ptr_eq(seen, g)) {
                            found.push((name, g.clone()));
                        }
                    }
                };
                match &object.call {
                    Callable::Native(f) if !known(*f as usize) => all.add(name.clone(), *f as usize),
                    Callable::Bound(bound) => meet(&Value::Obj(bound.target.clone()), name.clone()),
                    _ => {}
                }
                let functions = object.props.iter().filter(|(_, p)| !p.accessor() && p.value().is_callable());
                functions.for_each(|(key, p)| meet(&p.value(), super::builtins::shown_key(&engine.interp, &name, &key)));
            }
        }
        all
    }

    fn add(&mut self, name: String, code: usize) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.names.entry(code) {
            e.insert(name.clone());
            self.codes.insert(name, code);
        }
    }

    pub fn name(&self, f: NativeFn) -> Option<&str> {
        self.names.get(&(f as usize)).map(String::as_str)
    }

    pub fn code(&self, name: &str) -> Option<NativeFn> {
        // SAFETY: it is the address of a function of this type.
        self.codes.get(name).map(|code| unsafe { std::mem::transmute::<usize, NativeFn>(*code) })
    }
}
