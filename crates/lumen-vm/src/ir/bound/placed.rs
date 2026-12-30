//! Puts the bodies of natives in place of the calls that can run them.
//!
//! A program can store a native anywhere and replace what it found under a name, so a name only says which native a call
//! probably runs. The call gets a test for that very native ([`Op::RunsBound`]), and behind it the body.
use super::super::definitions::{instead, Way};
use super::super::splice::{replace_with, Straight};
use super::super::{inline, opt, prune, verify, Binding, Builder, Const, FuncId, Function, Intrinsic, Module, Op, Reg, Results};
use lumen_common::native::body::Body;
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;
/// A body of more steps stays a call.
const MOST_STEPS: usize = 200;

/// A native with a body, of a module that the program asks for.
struct Native {
    module: String,
    member: String,
    /// The constants after the name of the module in [`Intrinsic::BoundModule`].
    view: Vec<Const>,
    body: Body,
    /// Its number for [`Op::RunsBound`] and its function, once something uses it.
    made: Option<(u32, FuncId)>,
}

/// `bodies` gives what members of a native module do, by the names they have for a host.
pub(crate) fn module(m: &mut Module, bodies: &mut dyn FnMut(&str, &str) -> Result<Vec<(String, Body)>, String>) -> Result<(), String> {
    let mut natives = natives(m, bodies)?;
    if natives.is_empty() { return Ok(()); }
    let members = members(m);
    let mut count = 0;
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let straight = Straight::of(f);
        let mut found: BTreeMap<usize, usize> = (0..f.code.len())
            .filter_map(|pc| Some((pc, site(m, &natives, &members, &straight, f, pc)?))).collect();
        if found.is_empty() { continue; }
        for (&pc, &at) in &found {
            let Native { body, view, member, made, .. } = &mut natives[at];
            if made.is_some() { continue; }
            let receiver = call(&m.functions[id].code[pc].op).is_some_and(|c| c.1.is_some());
            let [Const::Text(host), Const::Int(records), Const::Bool(camel), Const::Bool(exact_doubles)] = &view[..] else { unreachable!("checked before") };
            let host = std::str::from_utf8(host).map_err(|e| e.to_string())?;
            let binding = Binding { host, records: *records as u32, camel: *camel, exact_doubles: *exact_doubles };
            let mut g = super::function(member, body, binding, receiver, false, m.rules)?;
            g.traits.in_place = true;
            *made = Some((count, m.functions.len()));
            m.functions.push(g);
            count += 1;
        }
        let f = &mut m.functions[id];
        let (test, closure) = (f.regs, f.regs + 1);
        f.regs += 2;
        replace_with(f, |pc, op, out| {
            let way = found.remove(&pc).and_then(|at| natives[at].made).zip(call(&op));
            let Some(((index, function), (callee, receiver, args, results))) = way else {
                out.push(op);
                return vec![];
            };
            let args = args.iter().copied().chain([callee]).collect();
            let way = Way { test: Op::RunsBound { dst: test, src: callee, index }, function, receiver, args, results };
            instead(Default::default(), test, closure, vec![way], op).finish(out)
        });
        let _ = opt::function(m, id, true);
    }
    if count == 0 { return Ok(()); }
    let first = m.functions.len();
    m.functions.push(numbers(&natives)?);
    m.init.insert(0, first);
    inline::in_place(m);
    prune::module(m);
    verify::module(m).map_err(|why| format!("after running natives in place: {why}"))
}

/// The natives with a body of all modules that the program names itself.
fn natives(m: &Module, bodies: &mut dyn FnMut(&str, &str) -> Result<Vec<(String, Body)>, String>) -> Result<Vec<Native>, String> {
    let mut out: Vec<Native> = vec![];
    let mut seen: Vec<(String, Vec<Const>)> = vec![];
    for f in &m.functions {
        let mut straight = None;
        for (pc, i) in f.code.iter().enumerate() {
            let Op::Library { id: Intrinsic::BoundModule, args, .. } = &i.op else { continue };
            if args.len() != 5 { continue; }
            let straight = straight.get_or_insert_with(|| Straight::of(f));
            let constant = |r: Reg| match &f.code[straight.origin(f, pc, r)?.0].op { Op::Const { value, .. } => Some(value.clone()), _ => None };
            let Some(given) = args.iter().map(|&r| constant(r)).collect::<Option<Vec<Const>>>() else { continue };
            let [Const::Text(name), view @ ..] = &given[..] else { continue };
            let [Const::Text(host), Const::Int(_), Const::Bool(_), Const::Bool(_)] = view else { continue };
            let (Ok(name), Ok(host)) = (std::str::from_utf8(&name[..]), std::str::from_utf8(&host[..])) else { continue };
            if seen.iter().any(|(n, v)| n == name && v == view) { continue; }
            seen.push((name.to_owned(), view.to_vec()));
            out.extend(bodies(name, host)?.into_iter().filter(|(_, body)| body.steps.len() <= MOST_STEPS)
                .map(|(member, body)| Native { module: name.to_owned(), member, view: view.to_vec(), body, made: None }));
        }
    }
    Ok(out)
}

/// The names that global variables got their only value from: a field that the program reads somewhere.
fn members(m: &Module) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let (mut out, mut several) = (BTreeMap::new(), BTreeSet::new());
    for f in &m.functions {
        let mut straight = None;
        for (pc, i) in f.code.iter().enumerate() {
            let Op::SetGlobal { name: Const::Text(name), src, .. } = &i.op else { continue };
            let straight = straight.get_or_insert_with(|| Straight::of(f));
            let field = straight.origin(f, pc, *src).and_then(|(at, _)| match &f.code[at].op {
                Op::GetField { name: Const::Text(field), .. } => Some(field.to_vec()),
                _ => None,
            });
            match field {
                Some(field) if !out.contains_key(&name.to_vec()) => { out.insert(name.to_vec(), field); }
                _ => { several.insert(name.to_vec()); }
            }
        }
    }
    out.retain(|name, _| !several.contains(name));
    out
}

type Call<'a> = (Reg, Option<Reg>, &'a [Reg], Results);

fn call(op: &Op) -> Option<Call<'_>> {
    match op {
        Op::Call { callee, receiver, args, results: results @ Results::To { count: 0 | 1, .. } } if !args.open => Some((*callee, *receiver, &args.regs, *results)),
        _ => None,
    }
}

/// The native that the call at `pc` probably runs. Its arguments are all there.
fn site(m: &Module, natives: &[Native], members: &BTreeMap<Vec<u8>, Vec<u8>>, straight: &Straight, f: &Function, pc: usize) -> Option<usize> {
    let (callee, _, args, _) = call(&f.code[pc].op)?;
    let member = match &f.code[straight.origin(f, pc, callee)?.0].op {
        Op::GetField { name: Const::Text(name), .. } if !m.library.methods.iter().any(|(_, method, _)| method.as_bytes() == &name[..]) => &name[..],
        Op::GetGlobal { name: Const::Text(name), .. } => members.get(&name[..])?,
        _ => return None,
    };
    natives.iter().position(|n| n.member.as_bytes() == member && n.body.params.len() == args.len())
}

/// Gives the natives their numbers, before anything else runs.
fn numbers(natives: &[Native]) -> Result<Function, String> {
    let mut used: Vec<(u32, &Native)> = natives.iter().filter_map(|n| Some((n.made?.0, n))).collect();
    used.sort_by_key(|u| u.0);
    let mut b = Builder::new("<numbers of natives>", 0);
    for (index, n) in used {
        let body = Const::text(&n.body.to_string());
        let given = [Const::Int(i64::from(index)), body, Const::text(&n.module), Const::text(&n.member)].into_iter().chain(n.view.iter().cloned());
        let args: Vec<Reg> = given.map(|value| {
            let r = b.reg();
            b.constant(r, value);
            r
        }).collect();
        let none = b.reg();
        b.library(none, Intrinsic::BoundFunction, args);
    }
    b.ret(super::Args::none());
    b.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_abi::dynamic as abi;

    fn bodies(name: &str, host: &str) -> Result<Vec<(String, Body)>, String> {
        assert_eq!(host, "some");
        if name != "folds" { return Ok(vec![]); }
        let double = |member: &str| (member.to_owned(), Body::parse("f64; add 1 0 0; return 1").unwrap());
        Ok(vec![double("unused"), double("double"), double("each")])
    }

    /// Imports the module `name` and leaves it in the register given back.
    fn import(b: &mut Builder, name: &str) -> Reg {
        let args: Vec<Reg> = [Const::text(name), Const::text("some"), Const::Int(i64::from(abi::OBJECT)), Const::Bool(true), Const::Bool(true)].map(|c| {
            let r = b.reg();
            b.constant(r, c);
            r
        }).to_vec();
        let module = b.reg();
        b.library(module, Intrinsic::BoundModule, args);
        module
    }

    fn call(b: &mut Builder, callee: Reg, args: &[i64]) {
        let regs: Vec<Reg> = args.iter().map(|&n| {
            let r = b.reg();
            b.constant(r, Const::Int(n));
            r
        }).collect();
        b.emit(Op::Call { callee, receiver: None, args: regs.into(), results: Results::one(callee) });
        b.ret([callee]);
    }

    fn placed(functions: Vec<Builder>) -> Module {
        let functions: Vec<Function> = functions.into_iter().map(|b| b.finish().unwrap()).collect();
        let mut m = Module { init: (0..functions.len()).collect(), functions, ..Module::default() };
        m.library.methods = vec![(abi::ON_LIST, "each".into(), Intrinsic::ListForEach)];
        module(&mut m, &mut bodies).unwrap();
        m
    }

    fn field(name: &str, member: &str, args: &[i64]) -> Module {
        let mut b = Builder::new("main", 0);
        let module = import(&mut b, name);
        let callee = b.reg();
        b.get_field(callee, module, member);
        call(&mut b, callee, args);
        placed(vec![b])
    }

    fn tests(m: &Module) -> usize { m.functions.iter().flat_map(|f| &f.code).filter(|i| matches!(i.op, Op::RunsBound { .. })).count() }

    #[test]
    fn a_member_of_a_module_runs_in_place_behind_a_test() {
        let m = field("folds", "double", &[1]);
        assert_eq!(tests(&m), 1, "{m}");
        // The call is still there for another function under this name.
        assert!(m.functions[m.init[1]].code.iter().any(|i| matches!(i.op, Op::Call { .. })), "{m}");
        // The numbers come before the program, and only for what it uses.
        let first = &m.functions[m.init[0]].code;
        assert_eq!(first.iter().filter(|i| matches!(i.op, Op::Library { id: Intrinsic::BoundFunction, .. })).count(), 1);
        assert!(first.iter().any(|i| matches!(&i.op, Op::Const { value: Const::Text(t), .. } if &t[..] == b"double")), "{m}");
    }

    #[test]
    fn other_calls_stay_as_they_are() {
        for m in [field("other", "double", &[1]), field("folds", "double", &[1, 2]), field("folds", "more", &[1]), field("folds", "each", &[1])] {
            assert_eq!((tests(&m), m.init.len()), (0, 1), "{m}");
        }
    }

    #[test]
    fn a_global_variable_with_one_value_names_a_member() {
        for (stores, found) in [(&["double"][..], 1), (&["double", "double"], 0), (&["double", "unused"], 0)] {
            let mut b = Builder::new("imports", 0);
            let module = import(&mut b, "folds");
            for member in stores {
                let r = b.reg();
                b.get_field(r, module, *member);
                b.set_global("two", r);
            }
            b.ret(crate::ir::Args::none());
            let mut main = Builder::new("main", 0);
            let callee = main.reg();
            main.get_global(callee, "two");
            call(&mut main, callee, &[1]);
            assert_eq!(tests(&placed(vec![b, main])), found, "{stores:?}");
        }
    }
}
