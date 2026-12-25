//! The library as `ir/infer.rs` follows it: every declared table of names is a namespace with a number.
//! The table of the globals is one too.
use super::{Const, Global, Intrinsic, Module, Op, Operand};
use crate::aot_abi::dynamic::Hook;
use std::collections::BTreeMap;

pub(super) type SpaceId = u32;

/// The namespace of the globals.
pub(super) const GLOBALS: SpaceId = 0;

/// What a name of a namespace holds before the program stores anything there.
pub(super) enum Member {
    Space(SpaceId),
    Native(Intrinsic),
    Const(Const),
    /// Something nobody follows.
    Other,
}

impl Member {
    /// The namespace that whoever has the member can reach.
    pub fn leads(&self) -> Option<SpaceId> {
        match self {
            Self::Space(s) => Some(*s),
            Self::Native(id) if gives_globals(*id) => Some(GLOBALS),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Space {
    members: BTreeMap<Vec<u8>, Member>,
    call: Option<Intrinsic>,
    construct: Option<Intrinsic>,
}

pub(super) struct Spaces {
    all: Vec<Space>,
    /// The names under which a table holds what a call and a construction of it run.
    call: Vec<u8>,
    construct: Vec<u8>,
}

/// Whether the function returns the table of the globals.
pub(super) fn gives_globals(id: Intrinsic) -> bool { matches!(id, Intrinsic::Globals | Intrinsic::NilToGlobals) }

/// Whether the program holds such a function where nobody follows it.
pub(super) fn hides_globals(m: &Module) -> bool {
    let has = |c: &Const| c.any_intrinsic(gives_globals);
    m.library.methods.iter().chain(&m.library.properties).any(|e| gives_globals(e.2))
        || m.functions.iter().any(|f| f.defaults.iter().flatten().any(has) || f.code.iter().any(|i| match &i.op {
            Op::Const { value, .. } => !matches!(value, Const::Native(_)) && has(value),
            Op::Literal { value, .. } => has(value),
            Op::NewFilled { fill: value, .. } | Op::Binary { rhs: Operand::Const(value), .. } => has(value),
            Op::NewClass { members: Some(m), .. } => m.fields.iter().chain(&m.methods).any(has),
            _ => false,
        }))
}

impl Spaces {
    pub fn of(m: &Module) -> Self {
        let mut all = vec![Space::default()];
        fill(&mut all, GLOBALS, &m.library.globals);
        let hook = |role| m.library.hooks.iter().find(|(h, _)| *h == role).map(|(_, name)| name.as_bytes().to_vec()).unwrap_or_default();
        Self { all, call: hook(Hook::Call), construct: hook(Hook::Construct) }
    }

    pub fn len(&self) -> usize { self.all.len() }

    pub fn member(&self, s: SpaceId, name: &[u8]) -> Option<&Member> { self.all.get(s as usize)?.members.get(name) }

    /// The namespace that a global was declared to lead to.
    pub fn declared(&self, name: &str) -> Option<SpaceId> { self.member(GLOBALS, name.as_bytes()).and_then(Member::leads) }

    /// The namespaces that whoever has this one can reach.
    pub fn leads(&self, s: SpaceId) -> impl Iterator<Item = SpaceId> + '_ { self.all[s as usize].members.values().filter_map(Member::leads) }

    /// What a call of the namespace runs, and the name it is found by there.
    pub fn call(&self, s: SpaceId) -> Option<(Intrinsic, &[u8])> { Some((self.all.get(s as usize)?.call?, &self.call[..])) }

    pub fn construct(&self, s: SpaceId) -> Option<(Intrinsic, &[u8])> { Some((self.all.get(s as usize)?.construct?, &self.construct[..])) }
}

fn fill(all: &mut Vec<Space>, into: SpaceId, entries: &[(String, Global)]) {
    for (name, entry) in entries {
        let member = match entry {
            Global::Value(Const::Native(id)) => Member::Native(*id),
            Global::Value(value) => Member::Const(value.clone()),
            Global::ErrorClass { .. } => Member::Other,
            Global::Library(fields) => Member::Space(add(all, Space::default(), fields)),
            Global::Callable { call, construct, fields } =>
                Member::Space(add(all, Space { call: Some(*call), construct: *construct, ..Space::default() }, fields)),
        };
        all[into as usize].members.insert(name.as_bytes().to_vec(), member);
    }
}

fn add(all: &mut Vec<Space>, space: Space, fields: &[(String, Global)]) -> SpaceId {
    let id = all.len() as SpaceId;
    all.push(space);
    fill(all, id, fields);
    id
}
