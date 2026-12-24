//! Hash-free lexical resolution through guarded scope paths, including fresh activations.
use super::Chunk;
use crate::interpreter::{Binding, Env, Interp, Scope};
use crate::value::{Exotic, Gc, Value};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const MAX_DEPTH: usize = 8;

enum ScopeGuard {
    Exact {
        scope: Weak<RefCell<Scope>>,
        generation: u32,
    },
}

impl ScopeGuard {
    fn new(env: &Env, scope: &Scope) -> Self {
        Self::Exact {
            scope: Rc::downgrade(env),
            generation: scope.vars.generation(),
        }
    }

    fn matches(&self, pointer: *const RefCell<Scope>, scope: &Scope) -> bool {
        if scope.with_obj().is_some() {
            return false;
        }
        match self {
            Self::Exact {
                scope: expected,
                generation,
            } => pointer == expected.as_ptr() && scope.vars.generation() == *generation,
        }
    }
}

enum Holder {
    /// The guard of the scope that has it proves this entry has not moved.
    Binding(*const Binding),
    Global {
        object: crate::value::WeakGc,
        shape: u32,
        slot: usize,
    },
}

pub(super) struct NamePath {
    guards: Vec<ScopeGuard>,
    /// For a module import, the scopes it leads through, the last one with the binding. The
    /// importing scope, at its generation, keeps them.
    sources: Vec<ScopeGuard>,
    holder: Holder,
}

impl NamePath {
    /// The scope the path ends in, when every guard on the way still holds.
    fn resolve(&self, env: &Env) -> Option<*const RefCell<Scope>> {
        let mut pointer = Rc::as_ptr(env);
        for (index, guard) in self.guards.iter().enumerate() {
            let scope = unsafe { &*pointer }.try_borrow().ok()?;
            if !guard.matches(pointer, &scope) {
                return None;
            }
            if index + 1 == self.guards.len() {
                return self.sources_hold().then_some(pointer);
            }
            pointer = Rc::as_ptr(scope.parent.as_ref()?);
        }
        None
    }

    /// Whether the scopes of an import are as they were, once the guards on the way to it held.
    fn sources_hold(&self) -> bool {
        self.sources.iter().all(|guard| {
            let ScopeGuard::Exact { scope, .. } = guard;
            let pointer = scope.as_ptr();
            // SAFETY: the importing scope owns it.
            unsafe { &*pointer }.try_borrow().is_ok_and(|s| guard.matches(pointer, &s))
        })
    }

    /// What tells this path from others of the same name: where it starts and ends, and the generations of
    /// the scopes on it.
    #[cfg(feature = "jit")]
    pub(super) fn state(&self) -> (usize, usize, u32) {
        let first = self.guards.first().map_or(0, |ScopeGuard::Exact { scope, .. }| scope.as_ptr() as usize);
        let last = if let Holder::Binding(at) = self.holder { at as usize } else { 0 };
        let all = self.guards.iter().chain(&self.sources);
        (first, last, all.fold(0, |sum, ScopeGuard::Exact { generation, .. }| sum.wrapping_mul(31).wrapping_add(*generation)))
    }

    /// What native code checks for the binding this path leads to, while it holds.
    #[cfg(feature = "jit")]
    pub(super) fn proof(&self) -> Option<super::NameProof> {
        let Holder::Binding(binding) = self.holder else { return None };
        let ScopeGuard::Exact { scope, .. } = self.guards.first()?;
        let anchor = scope.upgrade()?;
        self.resolve(&anchor)?;
        let mut scopes = Vec::with_capacity(self.guards.len() + self.sources.len());
        for ScopeGuard::Exact { scope, generation } in self.guards.iter().chain(&self.sources) {
            let scope = scope.upgrade()?;
            if scope.try_borrow().ok()?.vars.generation() != *generation {
                return None;
            }
            scopes.push(scope);
        }
        Some(super::NameProof::new(&anchor, scopes, super::NameHolder::Binding { at: binding, import: !self.sources.is_empty() }))
    }

    /// The binding a scope-holder path resolves to, when it is initialized, no import, and (for
    /// `write`) mutable. Its address is stable until JS runs (only JS restructures a scope).
    fn binding_ptr(&self, env: &Env, write: bool) -> Option<*mut Binding> {
        self.resolve(env)?;
        let b: *mut Binding = match &self.holder {
            Holder::Binding(p) => *p as *mut Binding,
            Holder::Global { .. } => return None,
        };
        let bd = unsafe { &*b };
        (bd.initialized && !bd.import && (!write || bd.mutable && self.sources.is_empty())).then_some(b)
    }

    /// The global object's entry slot a global-holder path resolves to, while it is a data
    /// property at the recorded shape.
    fn global_slot(&self, interp: &Interp, env: &Env) -> Option<usize> {
        let Holder::Global {
            object,
            shape,
            slot,
        } = &self.holder
        else {
            return None;
        };
        let pointer = self.resolve(env)?;
        if pointer != Rc::as_ptr(&interp.global_env)
            || object.as_ptr() != Gc::as_ptr(&interp.global)
        {
            return None;
        }
        global_data_entry(interp, &interp.global, *shape, *slot).then_some(*slot)
    }

    fn read(&self, interp: &Interp, env: &Env) -> Option<Value> {
        // The caller's strong env handle owns the entire parent chain. No JS, GC or scope
        // mutation occurs during this walk, so borrowed pointers avoid per-hop Rc churn.
        let mut pointer = Rc::as_ptr(env);
        for (index, guard) in self.guards.iter().enumerate() {
            let scope = unsafe { &*pointer }.borrow();
            if !guard.matches(pointer, &scope) {
                return None;
            }
            if index + 1 == self.guards.len() {
                return self.sources_hold().then(|| self.read_holder(interp, pointer))?;
            }
            pointer = Rc::as_ptr(scope.parent.as_ref()?);
        }
        None
    }

    fn read_holder(
        &self,
        interp: &Interp,
        scope_pointer: *const RefCell<Scope>,
    ) -> Option<Value> {
        let binding = match &self.holder {
            Holder::Binding(pointer) => unsafe { &**pointer },
            Holder::Global {
                object,
                shape,
                slot,
            } => {
                if scope_pointer != Rc::as_ptr(&interp.global_env)
                    || object.as_ptr() != Gc::as_ptr(&interp.global)
                {
                    return None;
                }
                return global_value(interp, &interp.global, *shape, *slot);
            }
        };
        (binding.initialized && !binding.import).then(|| binding.value.clone())
    }

    fn build(interp: &Interp, env: &Env, name: &str) -> Option<(Self, Value)> {
        let mut guards = Vec::new();
        let mut current = env.clone();
        for depth in 0..MAX_DEPTH {
            let scope = current.borrow();
            if scope.with_obj().is_some() {
                return None;
            }
            guards.push(ScopeGuard::new(&current, &scope));
            if let Some(binding) = scope.vars.get(name) {
                if binding.import {
                    let (from, local) = scope.import_of(name)?;
                    return Self::imported(guards, from.clone(), local.clone());
                }
                if !binding.initialized {
                    return None;
                }
                // Direct bindings already have a native NameIc path. This is the fallback for
                // deeper resolutions, including depth one when the reader has no activation.
                if depth == 0 {
                    return None;
                }
                let holder = Holder::Binding(binding as *const Binding);
                return Some((Self { guards, sources: Vec::new(), holder }, binding.value.clone()));
            }
            if Rc::ptr_eq(&current, &interp.global_env) {
                if depth == 0 || interp.global_proxy.is_some() {
                    return None;
                }
                let global = interp.global.borrow();
                let slot = global.props.slot_of(name)?;
                let shape = global.props.shape();
                drop(global);
                let value = global_value(interp, &interp.global, shape, slot)?;
                let holder = Holder::Global {
                    object: Gc::downgrade(&interp.global),
                    shape,
                    slot,
                };
                return Some((Self { guards, sources: Vec::new(), holder }, value));
            }
            let parent = scope.parent.clone()?;
            drop(scope);
            current = parent;
        }
        None
    }

    /// The path of an import of `local` in `from`, found behind `guards`.
    fn imported(guards: Vec<ScopeGuard>, mut from: Env, mut local: String) -> Option<(Self, Value)> {
        let mut sources = Vec::new();
        for _ in 0..MAX_DEPTH {
            let next = {
                let scope = from.try_borrow().ok()?;
                let binding = scope.vars.get(&local)?;
                if scope.with_obj().is_some() || !binding.import && !binding.initialized {
                    return None;
                }
                sources.push(ScopeGuard::new(&from, &scope));
                if !binding.import {
                    let holder = Holder::Binding(binding as *const Binding);
                    return Some((Self { guards, sources, holder }, binding.value.clone()));
                }
                scope.import_of(&local)?.clone()
            };
            (from, local) = next;
        }
        None
    }
}

fn global_value(interp: &Interp, object: &Gc, shape: u32, slot: usize) -> Option<Value> {
    if !interp.ordinary_get_ptr(Gc::as_ptr(object) as usize) {
        return None;
    }
    let object = object.borrow();
    if !matches!(object.exotic, Exotic::None) || object.props.shape() != shape {
        return None;
    }
    let property = object.props.entry_at(slot)?;
    (!property.accessor()).then(|| property.value())
}

/// [`global_value`] without producing the value: whether `slot` is still a data property of an
/// ordinary `object` at `shape`.
fn global_data_entry(interp: &Interp, object: &Gc, shape: u32, slot: usize) -> bool {
    if !interp.ordinary_get_ptr(Gc::as_ptr(object) as usize) {
        return false;
    }
    let object = object.borrow();
    matches!(object.exotic, Exotic::None)
        && object.props.shape() == shape
        && object.props.entry_at(slot).is_some_and(|p| !p.accessor())
}

/// Write `value` to the global object's entry `slot` when it is a writable data property of an
/// ordinary global; `Err(value)` otherwise.
pub(super) fn global_store(interp: &Interp, slot: usize, value: Value) -> Result<(), Value> {
    if !interp.ordinary_get_ptr(Gc::as_ptr(&interp.global) as usize) {
        return Err(value);
    }
    let Ok(mut g) = interp.global.try_borrow_mut() else {
        return Err(value);
    };
    if !matches!(g.exotic, Exotic::None) {
        return Err(value);
    }
    #[cfg(feature = "jit")]
    let over = g.props.data_word(slot).filter(|&w| w != crate::value::PACK_UNDEFINED).map(|_| g.props.shape());
    if !g.props.write_data_slot(slot, &value) {
        return Err(value);
    }
    g.wrote(slot as u32);
    #[cfg(feature = "jit")]
    if let Some(shape) = over {
        crate::value::expect_writes(shape, slot as u32);
    }
    Ok(())
}

impl Chunk {
    /// A cached free-name write through the guarded path (see [`Chunk::name_path_hit`]);
    /// `Err(value)` when the path does not prove a plain writable target.
    pub(super) fn name_path_store(
        &self,
        interp: &Interp,
        env: &Env,
        cache: u32,
        value: Value,
    ) -> Result<(), Value> {
        let paths = self.name_paths[cache as usize].borrow();
        let Some(path) = paths.as_ref() else {
            return Err(value);
        };
        if let Some(b) = path.binding_ptr(env, true) {
            drop(paths);
            // SAFETY: the path's guards prove the binding live and unmoved.
            let b = unsafe { &mut *b };
            b.value = value;
            b.note_assigned();
            return Ok(());
        }
        match path.global_slot(interp, env) {
            Some(slot) => {
                drop(paths);
                global_store(interp, slot, value)
            }
            None => Err(value),
        }
    }

    pub(super) fn name_path_hit(&self, interp: &Interp, env: &Env, cache: u32) -> Option<Value> {
        self.name_paths[cache as usize]
            .borrow()
            .as_ref()?
            .read(interp, env)
    }

    pub(super) fn name_path_fill(
        &self,
        interp: &Interp,
        env: &Env,
        name: u32,
        cache: u32,
    ) -> Option<Value> {
        let (path, value) = NamePath::build(interp, env, &self.names[name as usize])?;
        if let Holder::Global { shape, slot, .. } = path.holder {
            self.seed_static_global(interp, env, cache, shape, slot);
        }
        *self.name_paths[cache as usize].borrow_mut() = Some(path);
        Some(value)
    }

    /// Seed the static-path mode of cache `cache` (see [`crate::bytecode::NameIc`]) when the
    /// guarded path just built ends in a chain of at most `STATIC_CHAIN` plain scopes under the
    /// global scope, starting at the run environment.
    fn seed_static_global(&self, interp: &Interp, env: &Env, cache: u32, shape: u32, slot: usize) {
        let anchor = env.clone();
        let mut chain = super::NameChain::EMPTY;
        let mut anchor_gen = 0;
        let mut current = anchor.clone();
        loop {
            let parent = {
                let Ok(scope) = current.try_borrow() else {
                    return;
                };
                if scope.with_obj().is_some() {
                    return;
                }
                let generation = scope.vars.generation();
                match chain.depth {
                    0 => anchor_gen = generation,
                    hop => chain.gens[hop as usize - 1] = generation,
                }
                chain.depth += 1;
                match &scope.parent {
                    Some(parent) => parent.clone(),
                    None => return,
                }
            };
            if Rc::ptr_eq(&parent, &interp.global_env) {
                break;
            }
            if chain.depth as usize == super::STATIC_CHAIN {
                return;
            }
            current = parent;
        }
        let Ok(global) = interp.global_env.try_borrow() else {
            return;
        };
        self.name_chains[cache as usize].set(chain);
        self.name_caches[cache as usize].set(super::NameIc {
            env: Rc::as_ptr(&anchor) as usize | 4,
            binding: ((shape as u64) << 32) | slot as u64,
            gen: anchor_gen,
            act_gen: global.vars.generation(),
        });
        drop(global);
        self.name_pins.borrow_mut()[cache as usize] = Some(Rc::downgrade(&anchor));
    }
}

#[cfg(test)]
mod tests {
    use super::NamePath;
    use crate::interpreter::{new_scope, new_var_scope_with_bindings, Binding, VarMap};
    use crate::value::Value;
    use crate::Engine;

    #[test]
    fn paths_follow_live_values_and_reject_shadowing_and_different_ancestors() {
        let engine = Engine::new();
        let parent = new_scope(Some(engine.interp.global_env.clone()));
        parent
            .borrow_mut()
            .vars
            .insert("x", Binding::data(Value::Num(7.0), true, true));
        let first = new_var_scope_with_bindings(Some(parent.clone()), VarMap::default());
        let (path, value) = NamePath::build(&engine.interp, &first, "x").unwrap();
        assert!(matches!(value, Value::Num(7.0)));
        parent.borrow_mut().vars.get_mut("x").unwrap().value = Value::Num(9.0);
        assert!(matches!(
            path.read(&engine.interp, &first),
            Some(Value::Num(9.0))
        ));
        let other = new_scope(Some(engine.interp.global_env.clone()));
        other
            .borrow_mut()
            .vars
            .insert("x", Binding::data(Value::Num(11.0), true, true));
        let third = new_var_scope_with_bindings(Some(other), VarMap::default());
        assert!(path.read(&engine.interp, &third).is_none());
        first
            .borrow_mut()
            .vars
            .insert("x", Binding::data(Value::Num(13.0), true, true));
        assert!(path.read(&engine.interp, &first).is_none());
        parent.borrow_mut().vars.remove("x");
        assert!(path.read(&engine.interp, &first).is_none());
    }

    #[test]
    fn nested_global_reads_follow_shadowing_and_writes() {
        let mut engine = Engine::new();
        let src = "globalThis.GV = 1; (function () { function get() { return GV; } const o = []; \
                   for (let i = 0; i < 3; i++) o.push(get()); globalThis.GV = 2; o.push(get()); \
                   eval('var GV = 5'); o.push(get()); return o.join(); })()";
        assert!(
            matches!(engine.eval(src, false).unwrap(), crate::Completion::Value(v) if v == "1,1,1,2,5")
        );
    }

    #[test]
    fn global_paths_reject_accessors_deletion_and_other_realms() {
        let mut engine = Engine::new();
        engine.eval("globalThis.pathValue=3", false).unwrap();
        let env = new_scope(Some(engine.interp.global_env.clone()));
        let (path, _) = NamePath::build(&engine.interp, &env, "pathValue").unwrap();
        engine.eval("globalThis.pathValue=5", false).unwrap();
        assert!(matches!(
            path.read(&engine.interp, &env),
            Some(Value::Num(5.0))
        ));
        let other = Engine::new();
        assert!(path.read(&other.interp, &env).is_none());
        engine.eval("globalThis.getterCalls=0; Object.defineProperty(globalThis,'pathValue',{configurable:true,get(){getterCalls++;return 7}})", false).unwrap();
        assert!(path.read(&engine.interp, &env).is_none());
        assert!(NamePath::build(&engine.interp, &env, "pathValue").is_none());
        assert!(
            matches!(engine.eval("getterCalls", false).unwrap(), crate::Completion::Value(v) if v == "0")
        );
        engine.eval("delete globalThis.pathValue", false).unwrap();
        assert!(path.read(&engine.interp, &env).is_none());
    }
}
