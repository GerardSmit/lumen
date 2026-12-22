//! Loops of the Array methods over a callback, as functions of the bytecode tier.
//!
//! A builtin that calls a function for every element enters the bytecode loop anew each time. Its
//! loop written in JS and compiled once per callback calls the callback as any function calls
//! another: the feedback of that call has one callee, so native code runs it in place, and a long
//! loop goes on in native code as soon as there is some.
//!
//! The builtin stays in charge of everything else: it checks its arguments, makes the result and
//! runs the first calls itself. A walk has no line in stack traces ([`is_walk`]).
use super::*;
use crate::ast::{Function, Stmt};
use crate::value::{Callable, Exotic};
use std::cell::OnceCell;

/// A method's loop from index `k` to `n` of the array `a` with the callback `f`. It gives what the
/// method gives, `r` for those that build something.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Walk {
    ForEach,
    Some,
    Every,
    Find,
    FindIndex,
    Map,
    /// The kept elements go to `r` from index `j`.
    Filter,
    Reduce,
    /// A stable merge sort of `a` by the comparator `f`: `r` and `j` are lists of the indices up to
    /// `n`, and it gives the one that has them in order.
    Sort,
}

const COUNT: usize = 9;

/// Runs of eight by insertion, then merges of runs that are not in order as they are.
const SORT: &str = "function w(f,a,n,k,p,q){\"use strict\";\
for(let s=0;s<n;s+=8){const e=s+8<n?s+8:n;for(let x=s+1;x<e;x++){const i=p[x],v=a[i];let y=x;\
while(y>s&&+f(a[p[y-1]],v)>0){p[y]=p[y-1];y--}p[y]=i}}\
for(let h=8;h<n;h*=2){for(let s=0;s<n;s+=2*h){const m=s+h<n?s+h:n,e=m+h<n?m+h:n;let x=s,y=m,z=s;\
if(m<e&&+f(a[p[m-1]],a[p[m]])>0){while(x<m&&y<e)q[z++]=+f(a[p[x]],a[p[y]])>0?p[y++]:p[x++]}\
while(x<m)q[z++]=p[x++];while(y<e)q[z++]=p[y++]}const t=p;p=q;q=t}\
return p}";

/// A name no function in source text has.
const NAME: &str = "%walk%";

impl Walk {
    /// A hole is an element the prototypes do not have either, which reads as `undefined`.
    fn source(self) -> String {
        let (each, end) = match self {
            Walk::ForEach => ("if(v!==undefined||k in a)f(v,k,a)", ""),
            Walk::Some => ("if((v!==undefined||k in a)&&f(v,k,a))return true", "return false"),
            Walk::Every => ("if((v!==undefined||k in a)&&!f(v,k,a))return false", "return true"),
            Walk::Find => ("if(f(v,k,a))return v", ""),
            Walk::FindIndex => ("if(f(v,k,a))return k", "return -1"),
            Walk::Map => ("if(v!==undefined||k in a)r[k]=f(v,k,a)", "return r"),
            Walk::Filter => ("if((v!==undefined||k in a)&&f(v,k,a))r[j++]=v", "return r"),
            Walk::Reduce => ("if(v!==undefined||k in a)r=f(r,v,k,a)", "return r"),
            Walk::Sort => return SORT.into(),
        };
        format!("function w(f,a,n,k,r,j){{\"use strict\";for(;k<n;k++){{const v=a[k];{each}}}{end}}}")
    }
}

/// The walks made, by callback, and the functions they are copies of.
#[derive(Default)]
pub(crate) struct Walks {
    of: Vec<Made>,
    next: usize,
    sources: [Option<Rc<Function>>; COUNT],
}

struct Made {
    /// The callback's function, which stays the one at its address.
    callback: Rc<Function>,
    op: Walk,
    walk: Value,
}

/// The walks kept: a callback whose walk made room for another gets a new one.
const KEPT: usize = 128;
/// Calls of a callback, made or to come, that are worth a loop of its own.
const CALLS: u32 = 200;

/// Whether `o`, a function object of a frame, is a walk.
pub(crate) fn is_walk(o: &Gc) -> bool {
    o.try_borrow().is_ok_and(|b| matches!(&b.call, Callable::User(u) if u.func.name.as_deref() == Some(NAME)))
}

/// Whether elements of `o` are found the way the bytecode finds them, with no code to run.
fn plain(i: &Interp, o: &Gc) -> bool {
    matches!(o.borrow().exotic, Exotic::Array) && i.ordinary_get_ptr(Gc::as_ptr(o) as usize) && i.array_append_unshadowed(o)
}

/// The walk `op` of `callback` over `o`, if it is one over an array of the program, when `left` more
/// calls are worth one, or why not.
pub(super) fn of(i: &mut Interp, op: Walk, callback: &Value, o: Option<&Gc>, left: usize) -> Result<Value, No> {
    let Value::Obj(c) = callback else { return Err(No::Never) };
    if i.vm_shared.debug.attached() || i.multi_realm() || o.is_some_and(|o| !plain(i, o)) {
        return Err(No::Never);
    }
    let Some(closure) = shared::direct_closure(c) else { return Err(No::Never) };
    if left < CALLS as usize && closure.proto.tier.calls.get() < CALLS {
        return Err(No::NotYet);
    }
    let func = match &c.borrow().call {
        Callable::User(u) => u.func.clone(),
        _ => return Err(No::Never),
    };
    if let Some(m) = i.vm_shared.walks.of.iter().find(|m| m.op == op && Rc::ptr_eq(&m.callback, &func)) {
        return Ok(m.walk.clone());
    }
    let walk = make(i, op).ok_or(No::Never)?;
    let made = Made { callback: func, op, walk: walk.clone() };
    let walks = &mut i.vm_shared.walks;
    if walks.of.len() < KEPT {
        walks.of.push(made);
    } else {
        let at = walks.next % KEPT;
        walks.next = at + 1;
        drop(std::mem::replace(&mut walks.of[at], made));
    }
    Ok(walk)
}

/// Why there is no walk: this one loop is not for it, or not so far.
pub(super) enum No {
    Never,
    NotYet,
}

fn make(i: &mut Interp, op: Walk) -> Option<Value> {
    let source = match &i.vm_shared.walks.sources[op as usize] {
        Some(f) => f.clone(),
        None => {
            let body = crate::parser::parse_script(&op.source(), false).ok()?;
            let Some(Stmt::FuncDecl(f)) = body.into_iter().next() else { return None };
            f.ensure_body().ok()?;
            i.vm_shared.walks.sources[op as usize] = Some(f.clone());
            f
        }
    };
    let mut f = (*source).clone();
    f.name = Some(NAME.into());
    f.code = OnceCell::new();
    f.fn_maps = OnceCell::new();
    let f = Rc::new(f);
    let code = crate::ir::compile_function(i, &f)?;
    f.release_body();
    let _ = f.code.set(Some(code));
    let env = i.global_env.clone();
    Some(i.make_function(f, env))
}
