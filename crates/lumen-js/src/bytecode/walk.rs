//! Loops of the Array methods over a callback, as functions of the bytecode tier.
//!
//! A builtin that calls a function for every element enters the bytecode loop anew each time. Its
//! loop written in JS and compiled once per callback calls the callback as any function calls
//! another: the feedback of that call has one callee, so native code runs it in place, and a long
//! loop goes on in native code as soon as there is some.
//!
//! The builtin stays in charge of everything else: it checks its arguments, makes the result and
//! runs the first calls itself. A walk has no line of its own in stack traces ([`shown`]).
//!
//! Native code that knows the builtin and its callback enters the walk itself
//! ([`Thread::note_stand_in`](lumen_vm::bytecode::Thread::note_stand_in)): with the arguments of the
//! method and the array, from which it starts at the first element.
//!
//! An op that says what it does ([`FnDesc::body`](lumen_bind::FnDesc::body)) gets such a function too, which
//! does all of its work ([`body`]).
use super::*;
use crate::ast::{Function, Stmt};
use crate::value::{Callable, Exotic};
use std::cell::OnceCell;

/// A method's loop from index `k` to `n` of the array `a` with the callback `f`, over all of it when
/// there is no `n`. It gives what the method gives, `r` for those that build something.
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
    /// These go through `a` from its end, with index `k` as the last that is left out.
    FindLast,
    FindLastIndex,
    ReduceRight,
    /// What the callback gives goes to `r` by the function `j` ([`Walks::append`]).
    FlatMap,
    /// `Map` for the methods that make a list of something else: they pass only the element and its
    /// index.
    From,
    /// A stable merge sort of `a` by the comparator `f`: `r` and `j` are lists of the indices up to
    /// `n`, and it gives the one that has them in order.
    Sort,
    /// `ForEach` of the Set `a`, which a loop over it goes through as the method does.
    Values,
    /// `ForEach` of the Map `a`.
    Entries,
    /// `From` for what a loop over `a` finds, which may change on the way.
    Each,
    /// Like `Sort`, with the numbers themselves in the two runs.
    SortNumbers,
}

const COUNT: usize = Walk::SortNumbers as usize + 1;

/// The same stable merge walk on either numbers or indices into the
/// private snapshot. Only the latter need indirection on comparison.
fn sort(numbers: bool) -> String {
    let read = |slot: &str| if numbers { slot.to_owned() } else { format!("a[{slot}]") };
    format!(r#"function w(f,a,n,k,p,q){{"use strict";
        let first=1;
        while(first<n && !(+f({here},{before})<0))first++;
        if(first===n)return p;
        for(let s=0;s<n;s+=8){{
            const e=s+8<n?s+8:n;
            for(let x=first>s+1?first:s+1;x<e;x++){{
                const i=p[x],v={value};let y=x;
                while(y>s && +f(v,{prev})<0){{p[y]=p[y-1];y--}}
                if(y!==x)p[y]=i;
            }}
        }}
        for(let h=8;h<n;h*=2){{
            for(let s=0;s<n;s+=2*h){{
                const m=s+h<n?s+h:n,e=m+h<n?m+h:n;let x=s,y=m,z=s;
                if(m<e && +f({next},{last})<0){{
                    while(x<m && y<e){{
                        const l=p[x],r=p[y];
                        if(+f({right},{left})<0){{q[z++]=r;y++}}else{{q[z++]=l;x++}}
                    }}
                }}
                while(x<m)q[z++]=p[x++];while(y<e)q[z++]=p[y++];
            }}
            const t=p;p=q;q=t
        }}
        return p
    }}"#, before=read("p[first-1]"), here=read("p[first]"), value=read("i"), prev=read("p[y-1]"),
        last=read("p[m-1]"), next=read("p[m]"), left=read("l"), right=read("r"))
}

/// How the names of walks start, as those of no function in source text do. What the loop is of follows.
const NAME: &str = "%walk%";

impl Walk {
    /// A hole is an element the prototypes do not have either, which reads as `undefined`. There are
    /// none to skip when `whole`.
    fn source(self, whole: bool) -> String {
        let has = if whole { "" } else { "if(v!==undefined||i in a)" };
        let (has, each, end) = match self {
            Walk::ForEach => (has, "f(v,i,a)", ""),
            Walk::Some => (has, "if(f(v,i,a))return true", "return false"),
            Walk::Every => (has, "if(!f(v,i,a))return false", "return true"),
            Walk::Find => ("", "if(f(v,i,a))return v", ""),
            Walk::FindIndex => ("", "if(f(v,i,a))return i", "return -1"),
            // Holes at the end are part of the length only.
            Walk::Map if !whole => (has, "r[i]=f(v,i,a)", "if(r.length!==m)r.length=m;return r"),
            Walk::Map => (has, "r[i]=f(v,i,a)", "return r"),
            Walk::Filter => (has, "if(f(v,i,a))r[o++]=v", "return r"),
            Walk::FindLast => ("", "if(f(v,i,a))return v", ""),
            Walk::FindLastIndex => ("", "if(f(v,i,a))return i", "return -1"),
            Walk::Reduce | Walk::ReduceRight => (has, "r=f(r,v,i,a)", "return r"),
            Walk::FlatMap => (has, "j(r,f(v,i,a))", "return r"),
            Walk::From => ("", "r[i]=f(v,i)", "return r"),
            Walk::Sort | Walk::SortNumbers => return sort(self == Walk::SortNumbers),
            Walk::Values => return through("f(v,v,a)", ""),
            Walk::Entries => return through("f(v[1],v[0],a)", ""),
            Walk::Each => return through("r[k]=f(v,k++)", "return r"),
        };
        let takes = if self.reduces() { "f,r,a,n,k" } else { "f,a,n,k,r,j" };
        // The loop counts in variables of its own: a parameter that is not given is no number.
        let (made, own, given) = match self {
            Walk::Map => ("r=[];", "", ""),
            Walk::Filter => ("r=[];o=0;", ",o", "o=+j;"),
            _ => ("", "", ""),
        };
        if self.backwards() {
            let all = if whole { "" } else { "if(n===undefined)i=a.length;else " };
            return format!("function w({takes}){{\"use strict\";let i;{all}i=+k;while(i>0){{i--;const v=a[i];{has}{each}}}{end}}}");
        }
        let all = if whole { String::new() } else { format!("if(n===undefined){{{made}m=a.length;i=0}}else") };
        format!("function w({takes}){{\"use strict\";let i,m{own};{all}{{{given}m=+n;i=+k}}for(;i<m;i++){{const v=a[i];{has}{each}}}{end}}}")
    }

    pub(super) fn backwards(self) -> bool {
        matches!(self, Walk::FindLast | Walk::FindLastIndex | Walk::ReduceRight)
    }

    fn reduces(self) -> bool {
        matches!(self, Walk::Reduce | Walk::ReduceRight)
    }

    /// Whether it is right for every array that the method may be called on.
    fn general(self) -> bool {
        !matches!(self, Walk::Values | Walk::Entries | Walk::Each | Walk::Sort | Walk::SortNumbers)
    }

    /// What it takes, in its order.
    pub(super) fn args(self, f: Value, a: Value, [n, k]: [Value; 2], r: Value, j: Value) -> [Value; 6] {
        if self.reduces() { [f, r, a, n, k, j] } else { [f, a, n, k, r, j] }
    }

    /// The method as stack traces name it.
    fn method(self) -> &'static str {
        match self {
            Walk::ForEach => "Array.forEach",
            Walk::Some => "Array.some",
            Walk::Every => "Array.every",
            Walk::Find => "Array.find",
            Walk::FindIndex => "Array.findIndex",
            Walk::Map => "Array.map",
            Walk::Filter => "Array.filter",
            Walk::FindLast => "Array.findLast",
            Walk::FindLastIndex => "Array.findLastIndex",
            Walk::Reduce => "Array.reduce",
            Walk::ReduceRight => "Array.reduceRight",
            Walk::FlatMap => "Array.flatMap",
            Walk::From | Walk::Each => "Function.from",
            Walk::Sort | Walk::SortNumbers => "Array.sort",
            Walk::Values => "Set.forEach",
            Walk::Entries => "Map.forEach",
        }
    }
}

/// A walk that is a loop over `a` itself.
fn through(each: &str, end: &str) -> String {
    format!("function w(f,a,n,k,r,j){{\"use strict\";for(const v of a){each};{end}}}")
}

/// The walks made, by callback, and the functions they are copies of.
#[derive(Default)]
pub(crate) struct Walks {
    of: Vec<Made>,
    /// Where in `of` the walk is, by [`key`].
    at: crate::fasthash::FastMap<(usize, usize), usize>,
    next: usize,
    sources: [[Option<Rc<Function>>; 2]; COUNT],
    append: Option<Value>,
}

impl Walks {
    fn find(&self, key: (usize, usize)) -> Option<Value> {
        Some(self.of[*self.at.get(&key)?].walk.clone())
    }

    /// Keep a new one, in the place of one that nothing uses when there are many.
    fn keep(&mut self, made: Made) {
        let name = made.key;
        let count = self.of.len();
        let idle = |at: &usize| self.of[*at].walk.as_obj().is_none_or(|w| Gc::strong_count(w) == 1);
        let room = if count < KEPT { None } else { (0..count).map(|k| (self.next + k) % count).find(idle) };
        let at = if let Some(at) = room {
            self.next = at + 1;
            let old = std::mem::replace(&mut self.of[at], made);
            self.at.remove(&old.key);
            at
        } else {
            self.of.push(made);
            count
        };
        self.at.insert(name, at);
    }

    /// `flat_append` as a function that code can call.
    pub(crate) fn append(i: &mut Interp) -> Value {
        if let Some(f) = &i.vm_shared.walks.append {
            return f.clone();
        }
        let f = Value::Obj(i.make_native("append", 2, crate::builtins::flat_append));
        i.vm_shared.walks.append.insert(f).clone()
    }
}

struct Made {
    /// The callback's function, which stays the one at its address.
    _callback: Rc<Function>,
    key: (usize, usize),
    walk: Value,
}

/// What tells walks apart: the callback, and the loop or the address of what describes the op.
fn key(callback: &Rc<Function>, op: Walk, whole: bool) -> (usize, usize) {
    (Rc::as_ptr(callback) as usize, 2 * op as usize + usize::from(whole))
}

/// The walks kept, and those that native code enters besides: a callback whose walk made room for
/// another gets a new one.
const KEPT: usize = 128;
/// Calls of a callback, made or to come, that are worth a loop of its own.
const CALLS: u32 = 200;

/// The method that `o`, a function object of a frame, is the walk of, if it is one.
pub(crate) fn shown(o: &Gc) -> Option<String> {
    let b = o.try_borrow().ok()?;
    let Callable::User(u) = &b.call else { return None };
    u.func.name.as_deref()?.strip_prefix(NAME).map(str::to_string)
}

/// Whether `code` is that of a walk or of a function that does the work of an op.
#[cfg(feature = "embed")]
pub(super) fn is_walk(code: &shared::Data) -> bool {
    code.ir.as_ref().is_some_and(|ir| ir.func.name.as_deref().is_some_and(|name| name.starts_with(NAME)))
}

/// Whether elements of `o` are found the way the bytecode finds them, with no code to run.
fn plain(i: &Interp, o: &Gc) -> bool {
    matches!(o.borrow().exotic, Exotic::Array) && i.ordinary_get_ptr(Gc::as_ptr(o) as usize) && i.array_append_unshadowed(o)
}

/// The walk `op` of `callback` over `o`, if it is one over a list of the program, when `left` more
/// calls are worth one, or why not. With it whether it is for any array.
pub(super) fn of(i: &mut Interp, op: Walk, callback: &Value, o: Option<&Gc>, left: u64) -> Result<(Value, bool), No> {
    let Value::Obj(c) = callback else { return Err(No::Never) };
    // Every index of a typed array has an element, which only the engine reads.
    let whole = o.is_some_and(|o| i.typed_arrays.contains_key(&(Gc::as_ptr(o) as usize)));
    if i.vm_shared.debug.attached() || i.multi_realm() || !whole && o.is_some_and(|o| !plain(i, o)) {
        return Err(No::Never);
    }
    let func = worth(i, c, callback, left)?;
    let (key, general) = (key(&func, op, whole), !whole && op.general());
    if let Some(walk) = i.vm_shared.walks.find(key) {
        return Ok((walk, general));
    }
    let walk = make(i, op, whole).ok_or(No::Never)?;
    i.vm_shared.walks.keep(Made { _callback: func, key, walk: walk.clone() });
    Ok((walk, general))
}

/// The function of the callback `c`, when `left` more calls of it are worth a loop of its own.
fn worth(i: &mut Interp, c: &Gc, callback: &Value, left: u64) -> Result<Rc<Function>, No> {
    if shared::ensure_written(i, callback).is_err() {
        return Err(No::Never);
    }
    let Some(closure) = shared::direct_closure(c) else { return Err(No::Never) };
    if left < u64::from(CALLS) && closure.proto.tier.calls.get() < CALLS {
        return Err(No::NotYet);
    }
    match &c.borrow().call {
        Callable::User(u) => Ok(u.func.clone()),
        _ => Err(No::Never),
    }
}

/// The function that does the work of `op` for calls with `callback`, once that was called often enough: it takes the
/// arguments and then the op itself. Stack traces name it for the first receiver `this` that it had.
#[cfg(feature = "embed")]
pub(super) fn body(i: &mut Interp, op: &'static lumen_bind::FnDesc, callback: &Value, this: &Value) -> Option<Value> {
    if i.vm_shared.debug.attached() || i.multi_realm() {
        return None;
    }
    let Value::Obj(c) = callback else { return None };
    let func = worth(i, c, callback, 0).ok()?;
    let key = (Rc::as_ptr(&func) as usize, std::ptr::from_ref(op) as usize + usize::from(!matches!(this, Value::Undefined)));
    if let Some(stand) = i.vm_shared.walks.find(key) {
        return Some(stand);
    }
    let steps = lumen_common::native::body::Body::parse(op.body?)?;
    let name = crate::embed::js_name(op);
    let f = lumen_vm::ir::bound::function(&name, &steps, crate::ir::BINDING, false, true, crate::ir::rules(true)).ok()?;
    let name = crate::interpreter::stack_trace::method_text(i, this, &name);
    let shown = Rc::new(Function::synthetic(Some(format!("{NAME}{name}")), Vec::new(), true, false));
    let code = crate::ir::write_function(i, &shown, f).ok()?;
    // Writing it gave `shown` the chunk without the closure.
    let mut whole = (*shown).clone();
    whole.code = OnceCell::from(Some(code));
    let env = i.global_env.clone();
    let stand = i.make_function(Rc::new(whole), env);
    i.vm_shared.walks.keep(Made { _callback: func, key, walk: stand.clone() });
    Some(stand)
}

/// How native code that runs the callback of `filter` or `map` in place makes the result.
#[cfg(feature = "jit")]
pub(crate) const LIST: lumen_vm::bytecode::jit::EachList = lumen_vm::bytecode::jit::EachList { room, list };

/// The most elements of a result made so: the memory stays.
#[cfg(feature = "jit")]
const ROOM: f64 = 65536.0;

// SAFETY: native code passes its interpreter and a live value.
#[cfg(feature = "jit")]
unsafe extern "C" fn room(lang: *mut u8, receiver: *const u8, n: f64) -> *mut u64 {
    let i = &mut (*(lang as *mut shared::JsLang)).0;
    let Value::Obj(o) = &*receiver.cast::<Value>() else { return std::ptr::null_mut() };
    if n > ROOM || !crate::builtins::makes_arrays(i, o) {
        return std::ptr::null_mut();
    }
    let room = &mut i.vm_shared.room;
    room.reserve(n as usize);
    room.as_mut_ptr()
}

// SAFETY: native code passes its interpreter and how many live words it left in `room`.
#[cfg(feature = "jit")]
unsafe extern "C" fn list(lang: *mut u8, n: usize) -> u64 {
    use crate::value::{Object, PackedValue};
    let i = &mut (*(lang as *mut shared::JsLang)).0;
    // PackedValue is transparent over the borrowed words. Map guards its result against
    // the hole and filter keeps only elements that passed elem_get_word.
    let run = std::slice::from_raw_parts(i.vm_shared.room.as_ptr().cast::<PackedValue>(), n);
    let o = if crate::interpreter::compact_arrays() {
        Object::new_array_of(i.array_proto.clone(), &[run.into()])
    } else {
        let Value::Obj(o) = i.make_array_iter(run.iter().map(PackedValue::unpack)) else { unreachable!("an array is an object") };
        o
    };
    Gc::into_raw(o) as u64
}

#[cfg(all(test, feature = "jit"))]
#[test]
fn walk_results_count_each_borrowed_word_once() {
    use crate::value::{Object, PackedValue, PACK_OBJ};
    let mut engine = crate::Engine::new();
    let item = Object::new(None);
    let borrowed = PackedValue::pack(Value::Obj(item.clone()));
    for n in [0, 1, 3, 64] {
        let room = &mut engine.interp.vm_shared.room;
        room.resize(n, borrowed.bits());
        // SAFETY: the live packed word lends its reference to every entry. The result
        // transfers one array handle, as for the generated call.
        let result = unsafe {
            let lang = std::ptr::from_mut(&mut *engine.interp).cast();
            PackedValue::from_bits(PACK_OBJ | list(lang, n)).into_value()
        };
        engine.interp.vm_shared.room.clear();
        assert_eq!(Gc::strong_count(&item), 2 + n);
        drop(result);
        assert_eq!(Gc::strong_count(&item), 2);
    }
}

/// Why there is no walk: this one loop is not for it, or not so far.
pub(super) enum No {
    Never,
    NotYet,
}

fn make(i: &mut Interp, op: Walk, whole: bool) -> Option<Value> {
    let source = match &i.vm_shared.walks.sources[op as usize][usize::from(whole)] {
        Some(f) => f.clone(),
        None => {
            let body = crate::parser::parse_script(&op.source(whole), false).ok()?;
            let Some(Stmt::FuncDecl(f)) = body.into_iter().next() else { return None };
            f.ensure_body().ok()?;
            i.vm_shared.walks.sources[op as usize][usize::from(whole)] = Some(f.clone());
            f
        }
    };
    let mut f = (*source).clone();
    f.name = Some(format!("{NAME}{}", op.method()).into());
    f.code = OnceCell::new();
    f.fn_maps = OnceCell::new();
    let f = Rc::new(f);
    let code = crate::ir::compile_function(i, &f)?;
    f.release_body();
    let _ = f.code.set(Some(code));
    let env = i.global_env.clone();
    Some(i.make_function(f, env))
}
