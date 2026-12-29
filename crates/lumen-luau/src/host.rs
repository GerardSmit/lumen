//! The host functions upstream's conformance runner (`tests/Conformance.test.cpp`,
//! `runConformance`) gives each script, for `lumen-luau --conformance`.

mod cfuncs;
pub mod dbg;
mod udata;

use lumen_luau::bind::Multi;
use lumen_luau::error::{LResult, LuauError};
use lumen_luau::obj::{new_native, new_table, table_mut};
use lumen_luau::table::Table;
use lumen_luau::value::Vec3;
use lumen_luau::{LuauCtx, Runtime, Value};
use lumen_vm::heap::Gc;
use std::rc::Rc;

fn native<N: lumen_bind::Native<lumen_luau::bind::Luau>>(name: &'static str) -> Value {
    new_native(name, <lumen_luau::bind::Luau as lumen_bind::Host>::entry::<N>().call, Vec::new())
}

/// `luaL_checkvector` in a function pushed without a name.
fn check_vec(v: Option<&Value>, n: usize) -> LResult<Vec3> {
    match v {
        Some(Value::Vector(v)) => Ok(*v),
        None => Err(LuauError::rt(format!("missing argument #{n} (vector expected)"))),
        Some(o) => Err(LuauError::rt(format!("invalid argument #{n} (vector expected, got {})", o.type_name()))),
    }
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    (a.x * b.x + a.y * b.y + a.z * b.z) as f64
}

/// `lua_vector_dot`.
#[lumen_bind::op(name = "Dot")]
fn vector_dot(#[varargs] args: &[Value]) -> LResult<f64> {
    Ok(dot(check_vec(args.first(), 1)?, check_vec(args.get(1), 2)?))
}

/// `lua_vector_index`: `Magnitude`, `Unit`, `Dot`, and the components.
#[lumen_bind::op(name = "__index")]
fn vector_index(#[varargs] args: &[Value]) -> LResult<Value> {
    let v = check_vec(args.first(), 1)?;
    let name = match args.get(1) {
        Some(Value::Str(s)) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
        _ => return Err(LuauError::rt("invalid argument #2 (string expected)")),
    };
    let mag = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    Ok(match name.as_str() {
        "Magnitude" => Value::Num(mag as f64),
        "Unit" => Value::Vector(v.map(|c| c * (1.0 / mag))),
        "Dot" => native::<vector_dot::Op>("Dot"),
        "x" | "X" => Value::Num(v.x as f64),
        "y" | "Y" => Value::Num(v.y as f64),
        "z" | "Z" => Value::Num(v.z as f64),
        n => return Err(LuauError::rt(format!("{n} is not a valid member of vector"))),
    })
}

/// `lua_vector_namecall`: `Dot` and `Cross`.
#[lumen_bind::op(name = "__namecall")]
fn vector_namecall(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Value> {
    let atom = rt.namecall_atom().map(|s| s.as_bytes().to_vec());
    match atom.as_deref() {
        Some(b"Dot") => Ok(Value::Num(dot(check_vec(args.first(), 1)?, check_vec(args.get(1), 2)?))),
        Some(b"Cross") => {
            let (a, b) = (check_vec(args.first(), 1)?, check_vec(args.get(1), 2)?);
            Ok(Value::Vector(Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)))
        }
        _ => Err(LuauError::rt(format!(
            "{} is not a valid method of vector",
            args.first().map_or("nil".into(), lumen_luau::ops::default_tostring)
        ))),
    }
}

/// `setupVectorHelpers`: a read-only vector metatable with `__index` and `__namecall`.
fn setup_vector_helpers(rt: &mut Runtime) {
    let mut mt = Table::new();
    mt.set_str("__index", native::<vector_index::Op>("__index"));
    mt.set_str("__namecall", native::<vector_namecall::Op>("__namecall"));
    mt.readonly = true;
    if let Value::Table(g) = new_table(mt) {
        rt.type_meta[Value::Vector(Vec3::default()).tag() as usize] = Some(g);
    }
}

/// `cYieldingIterator(max, index)`: ends at `max`, else yields `index + 1` and, resumed,
/// returns `index + 1, index + 1` (a C continuation).
#[lumen_bind::op(name = "cYieldingIterator")]
fn c_yielding_iterator(rt: &mut LuauCtx, max: f64, index: f64) -> Multi {
    if index >= max {
        return Multi(Vec::new());
    }
    let next = Value::Num(index + 1.0);
    let r = next.clone();
    rt.yield_with(Box::new(move |_, _| Ok(vec![r.clone(), r])));
    Multi(vec![next])
}

/// `coroutine.running`, where the script runs on the main state, which has no thread to give.
#[lumen_bind::op(name = "running")]
fn running_on_main(rt: &mut LuauCtx) -> Value {
    rt.running_coroutine().filter(|g| rt.main_coroutine().is_none_or(|m| !Gc::ptr_eq(g, &m))).map_or(Value::Nil, Value::Thread)
}

#[lumen_bind::module(name = "_G")]
pub mod conformance {
    use super::*;

    /// `print` is silenced unless the runner is verbose.
    #[op]
    pub fn print(#[varargs] args: &[Value]) {
        let _ = args;
    }

    /// Whether the calling function runs as native code (`luaG_isnative(L, 1)`).
    #[op]
    pub fn is_native(rt: &mut LuauCtx) -> bool {
        #[cfg(feature = "jit")]
        {
            rt.caller_is_native()
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = rt;
            false
        }
    }

    /// `is_native()`, waived (true) when the script runs without code generation.
    #[op]
    pub fn is_native_if_supported(rt: &mut LuauCtx) -> bool {
        #[cfg(feature = "jit")]
        {
            !rt.native_all || rt.caller_is_native()
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = rt;
            true
        }
    }

    /// Light userdata from a number or an object's identity (`tables.luau`).
    #[op]
    pub fn makelud(v: Value) -> Value {
        match v {
            Value::Num(n) => Value::LightUserdata(0, n as u32 as usize),
            v => Value::LightUserdata(0, v.identity()),
        }
    }

    /// The largest allocation that succeeds (`reallocSizeLimit`; 0: the default 8 MiB).
    #[op]
    pub fn setallocationlimit(rt: &mut LuauCtx, n: f64) {
        rt.set_alloc_limit(if n as usize == 0 { DEFAULT_ALLOC_LIMIT } else { n as usize });
    }

    #[op]
    pub fn setblockallocations(on: bool) {
        let _ = on;
    }

    /// A native that raises (`pcall.luau`).
    #[op]
    pub fn cxxthrow() -> LResult<()> {
        Err(LuauError::rt("oops"))
    }

    /// Resume coroutine `co` with `err` raised at its suspension point (`lua_resumeerror`).
    #[op]
    pub fn resumeerror(rt: &mut LuauCtx, co: Value, err: Value) -> LResult<Multi> {
        let Value::Thread(g) = co else {
            return Err(LuauError::rt("invalid argument #1 to 'resumeerror' (thread expected)"));
        };
        let _ = lumen_luau::lang::resume_error(rt, &g, err);
        Ok(Multi(Vec::new()))
    }
}

/// `limitedRealloc`'s default limit.
const DEFAULT_ALLOC_LIMIT: usize = 8 << 20;

/// Scripts upstream runs only with native code generation (`if (!codegen || !luau_codegen_supported()) return;`).
const NATIVE_ONLY: [&str; 3] = ["native.luau", "native_types.luau", "native_atomic_calls.luau"];

/// Set up `rt` as `runConformance` does for script `name`, with type information on
/// (`typeInfoLevel = 1`). The native-only scripts run with code generation (every function of
/// the script compiled when it loads, as `CodeGen::compile` of the module), the others without
/// it (upstream's default; the JIT still tiers them up by its own rules). False when upstream
/// would skip the script: a native-only one without a JIT.
pub fn setup(rt: &mut Runtime, name: &str) -> bool {
    if NATIVE_ONLY.contains(&name) {
        #[cfg(not(feature = "jit"))]
        return false;
        #[cfg(feature = "jit")]
        {
            if !rt.codegen_supported() {
                return false;
            }
            rt.native_all = true;
        }
    }
    rt.compile_opts.type_info_level = 1;
    if matches!(name, "pcall.luau" | "tables.luau") {
        rt.set_alloc_limit(DEFAULT_ALLOC_LIMIT);
    }
    lumen_luau::bind::install_module::<conformance::Module>(rt, None).expect("host functions");
    // `limitedstack` stays unset in every profile: the call limits are counts, not native stack
    // headroom, and `main` runs on a stack large enough for them in a debug build too.
    match name {
        "vector.luau" => setup_vector_helpers(rt),
        "userdata.luau" => udata::install(rt, &[("int64", "int64")]),
        "native_userdata.luau" | "udata_direct.luau" => {
            setup_vector_helpers(rt);
            udata::install(rt, &[("vec2", "vec2"), ("vertex", "vertex")]);
        }
        #[cfg(feature = "jit")]
        "native_atomic_calls.luau" => {
            setup_vector_helpers(rt);
            udata::install(rt, &[("vec2", "vec2"), ("vertex", "vertex")]);
            rt.compile_opts.userdata_types = ["vec2", "color", "mat3", "vertex"].map(Into::into).to_vec();
            rt.userdata_access = Some(udata::atomic_access);
        }
        "native_types.luau" => setup_vector_helpers(rt),
        "cyield.luau" => {
            for (n, f) in cfuncs::cyield_globals() {
                rt.set_global(n, f);
            }
        }
        "coroutinehost.luau" => {
            lumen_luau::bind::install_module::<cfuncs::coroutine_host::Module>(rt, None).expect("coroutine host");
        }
        "coverage.luau" => {
            rt.compile_opts.coverage_level = 2;
            rt.set_global("getcoverage", native::<getcoverage::Op>("getcoverage"));
        }
        "iter.luau" => rt.set_global("cYieldingIterator", native::<c_yielding_iterator::Op>("cYieldingIterator")),
        "debugger.luau" => dbg::install(rt),
        _ => {}
    }
    if let Value::Table(coroutine) = rt.get_global("coroutine") {
        table_mut(&coroutine).set_str("running", native::<running_on_main::Op>("running"));
    }
    rt.set_global("maxcstack", Value::Num(8000.0));
    true
}

/// `ndebug_upvalues.luau`: at the yield, the yielding function's first upvalue is 5.
pub fn ndebug_upvalues_yield(rt: &mut Runtime) -> LResult<()> {
    let frames = rt.main_frames();
    let f = frames.first().map(|(f, _)| f.clone()).unwrap_or_default();
    match lumen_luau::lang::upvalue(&f, 0) {
        Some(Value::Num(n)) if n == 5.0 => Ok(()),
        v => Err(LuauError::thrown(Value::str(format!("upvalue 1 is {v:?}, expected 5")))),
    }
}

/// `getcoverage(f)`: one table per function of `f` (itself first, then its nested functions in
/// order) with `name`, `linedefined`, `depth` and the hit count of every line that has a
/// counter (`lua_getcoverage`).
#[lumen_bind::op(name = "getcoverage")]
fn getcoverage(rt: &mut LuauCtx, f: Value) -> LResult<Value> {
    let proto = match &f {
        Value::Function(g) => match &g.borrow().kind {
            lumen_luau::obj::ObjKind::Closure(c) => Some(c.cl.proto.clone()),
            _ => None,
        },
        _ => None,
    };
    let Some(proto) = proto else {
        return Err(LuauError::rt(format!(
            "invalid argument #1 to 'getcoverage' (function expected, got {})",
            f.type_name()
        )));
    };
    let mut out = Vec::new();
    coverage_of(rt, &proto, 0, &mut out);
    Ok(new_table(Table::from_array(out)))
}

type Proto = lumen_vm::bytecode::Proto<Runtime>;

fn coverage_of(rt: &Runtime, p: &Rc<Proto>, depth: usize, out: &mut Vec<Value>) {
    let key = Rc::as_ptr(p) as usize;
    let mut t = Table::new();
    if !p.name.is_empty() && !p.data.hinted {
        t.set_str("name", Value::str(&*p.name));
    }
    t.set_str("linedefined", Value::Num(p.data.line as f64));
    t.set_str("depth", Value::Num(depth as f64));
    let mut hits: std::collections::BTreeMap<u32, u32> = Default::default();
    let mut pc = 0;
    while let Some(insn) = p.insn(pc) {
        if insn.opcode() == lumen_luau::extops::COVERAGE {
            let n = rt.coverage.get(&(key, pc as u32)).copied().unwrap_or(0);
            let e = hits.entry(p.line_at(pc)).or_insert(0);
            *e = (*e).max(n);
        }
        pc += insn.len as usize;
    }
    for (line, n) in hits {
        t.set_int(line as i64, Value::Num(n as f64));
    }
    out.push(new_table(t));
    for c in p.protos.iter() {
        coverage_of(rt, c, depth + 1, out);
    }
}
