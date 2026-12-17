//! GDScript on the dynamic tier: every script class, method, lambda and static initializer of a
//! script (and the scripts it loads) becomes a function of one module, whose body defines the
//! classes with the shared class services and runs the main class's `test` or `main`.

mod library;
mod lower;
mod plan;
mod steps;

use std::path::Path;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, DisplayStyle, Hook, Intrinsic, NumberFormat, Rules};
use lumen_vm::aot_abi::{CODE_POINTS, FROM_END};
use lumen_vm::bytecode::jit::llvm::dynamic::{Adapter, Const, FunctionFacts, Global, Program, Step};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Builder, Insn, Op, Proto};

use crate::compile::{self, GdProto};
use crate::lang::ext;
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::Value;
use plan::{Plan, VALUE_TYPES};

const MODULE_NAME: &str = "@module";
const VALUE_NAME: &str = "@value";

/// The adapter: rules, constants and the lowering of the GDScript extension opcodes.
pub struct Gd {
    plan: Plan,
}

impl Adapter<Runtime> for Gd {
    fn rules(&self) -> Rules {
        Rules::new(FROM_END, CODE_POINTS, NumberFormat::Rounded14)
            .with_display(DisplayStyle::Bracketed)
            .with(Rules::FALSY_ZERO)
            .with(Rules::FALSY_EMPTY_TEXT)
            .with(Rules::FALSY_EMPTY_TABLE)
            .with(Rules::MISSING_THROWS)
            .with(Rules::FIELDS_ARE_KEYS)
            .with(Rules::ADD_TEXT)
            .with(Rules::ADD_LISTS)
            .with(Rules::STRUCTURAL_EQUALITY)
            .with(Rules::ITERATES_KEYS)
            .with(Rules::INTEGER_POWER)
            .with(Rules::COMPONENTWISE_VALUES)
            .with(Rules::ITERATES_INTEGERS)
            .with(Rules::BINDS_METHODS)
            .with(Rules::TRUNCATED_POSITIONS)
            .with(Rules::STRUCTURAL_KEYS)
            .with(Rules::SHARED_CLASS_FIELDS)
            .with(Rules::PERCENT_FORMATS)
            .with(Rules::SEARCH_MISS_IS_ABSENT)
    }

    fn constant(&self, value: &Value) -> Option<Const> {
        Some(match value {
            Value::Bool(b) => Const::Bool(*b),
            Value::Int(i) => Const::Int(*i),
            Value::Float(f) => Const::Num(*f),
            Value::Str(s) | Value::StrName(s) | Value::NodePath(s) => Const::Text(s.as_str().as_bytes().to_vec()),
            // Tables, classes and vectors are module globals, loaded by `core`.
            _ => Const::Nil,
        })
    }

    fn facts(&self, p: &Proto<Runtime>) -> FunctionFacts {
        let mut f = FunctionFacts { required: usize::from(p.nparams), ..Default::default() };
        let key = Plan::proto_key(p);
        if self.plan.receiver_funcs.contains(&key) {
            f.flags |= abi::METHOD_BODY;
        }
        if self.plan.proto_class.contains_key(&key) {
            f.flags |= abi::METHOD_BODY;
            if p.data.coroutine {
                f.flags |= abi::ASYNC_BODY;
            }
        }
        let declared = 1 + p.data.nuser as usize;
        if usize::from(p.nparams) > declared {
            f.parameters = Some(declared);
            f.required = declared;
            if p.data.rest {
                f.flags |= abi::VARARG;
            }
        }
        f.temporaries = if &*p.name == MODULE_NAME {
            steps::module(&self.plan, 0).1
        } else {
            self.scratch(p)
        };
        f
    }

    fn extension(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Result<Vec<Step>, String> {
        self.lower_ext(p, pc, i).map(|(steps, _)| steps)
    }

    fn core(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        self.lower_core(p, pc, i)
    }

    fn globals(&self) -> Vec<(String, Global)> {
        library::globals()
    }

    fn methods(&self) -> Vec<(u8, &'static str, Intrinsic)> {
        library::methods()
    }

    fn hooks(&self) -> Vec<(Hook, &'static str)> {
        vec![(Hook::ToText, "_to_string"), (Hook::Next, "@iter_next")]
    }

    fn kind_names(&self) -> Vec<(u8, &'static str)> {
        vec![
            (abi::ON_TEXT, "String"),
            (abi::ON_LIST, "Array"),
            (abi::ON_MAP, "Dictionary"),
            (abi::ON_FUNCTION, "Callable"),
            (abi::ON_NUMBER, "float"),
            (abi::ON_BOOL, "bool"),
            (abi::ON_OBJECT, "Object"),
            (abi::ON_INTEGER, "int"),
            (abi::ON_NIL, "<null>"),
        ]
    }

    fn messages(&self) -> Vec<(u32, &'static str)> {
        vec![
            (abi::MSG_CALL_METHOD, "Invalid call. Nonexistent function '{1}' in base '{2}'."),
            (abi::MSG_ARITH, "Invalid operands '{1}' and '{2}' in operator '{0}'."),
            (abi::MSG_FIELD, "Invalid access to property or key '{1}' on a base object of type '{0}'."),
            (abi::MSG_INDEX, "Invalid access to property or key '{1}' on a base object of type '{0}'."),
            (abi::MSG_KEY, "Invalid access to property or key {0} on a base object of type 'Dictionary'."),
            (abi::MSG_STORE, "Invalid assignment of property or key '{1}' on a base object of type '{0}'."),
            (abi::MSG_NAME, "Identifier \"{0}\" not declared in the current scope."),
        ]
    }

    fn suspends(&self) -> bool {
        true
    }
}

fn data(name: &str, nuser: u32) -> GdProto {
    GdProto {
        path: "".into(),
        func: name.into(),
        types: Vec::new(),
        nuser,
        required: nuser,
        rest: false,
        coroutine: false,
        is_static: true,
        ret: TypeSpec::Variant,
        locals: Vec::new(),
        catch: None,
    }
}

/// A function of `params` registers whose only instruction is the extension `op` with `aux`,
/// returning register `params`.
fn synthetic(name: &str, params: usize, op: u8, aux: u32, vararg: bool) -> Result<Rc<Proto<Runtime>>, String> {
    if params >= 200 {
        return Err(format!("{name} takes too many parameters"));
    }
    let mut b = Builder::<Runtime>::new(name, params as u8, vararg);
    b.reserve(params as u8 + 1);
    b.ext(op, params as u8, 0, 0);
    b.aux(aux);
    b.abc(Op::Return, params as u8, 2, 0);
    let p = b.finish(data(name, params as u32)).map_err(|e| format!("{name}: {e}"))?;
    Ok(Rc::new(p))
}

pub(super) const UTILITIES: &[(&str, u32)] = &[("floori", 0), ("ceili", 1), ("roundi", 2), ("typeof", 3), ("range", 4), ("is_zero_approx", 5), ("is_equal_approx", 6), ("Callable", 7), ("is_instance_valid", 8), ("push_error", 10), ("push_warning", 11)];

/// The method number of the reader of a raw property slot.
pub(super) const RAW_GETTER: u32 = 0xfe;

/// The method number of `new` on a natively named class.
pub(super) const NATIVE_NEW: u32 = 0xfd;

/// The utility number of a function that calls the global named by its index.
pub(super) const CALLABLE_FORWARD: u32 = 9;

/// The `UTIL` number of the constructor of a packed array, with its type id in the bits above.
pub(super) const PACKED_NEW: u32 = 12;

/// The `UTIL` numbers of the `String` constructor and its static functions `chr` and `num`.
pub(super) const STRING_NEW: u32 = 13;
pub(super) const STRING_CHR: u32 = 14;
pub(super) const STRING_NUM: u32 = 15;

/// The method numbers of `get_class`, `free` and the print form of a freed object.
pub(super) const OBJECT_CLASS_NAME: u32 = 0xfc;
pub(super) const OBJECT_FREE: u32 = 0xfb;
pub(super) const FREED_TEXT: u32 = 0xfa;

/// The method numbers of the `Color` statics: `html_is_valid`, `html`, `hex`.
pub(super) const COLOR_HTML_VALID: u32 = 0xf0;
pub(super) const COLOR_HTML: u32 = 0xf1;
pub(super) const COLOR_HEX: u32 = 0xf2;
pub(super) const COLOR_FROM_STRING: u32 = 0xf3;

/// The method number of the print form of a compound type.
pub(super) const TEXT_METHOD: u32 = 0xff;

/// The method number of a geometry method; its index in the plan is in the bits above.
pub(super) const SHAPE_METHOD: u32 = 0xef;

/// The function a class that defines `_iter_init` installs as its iteration hook.
fn iteration() -> Result<Rc<Proto<Runtime>>, String> {
    let mut b = Builder::<Runtime>::new("@iter_next", 1, false);
    b.reserve(2);
    for op in [ext::ITER_START, ext::ITER_ADVANCE, ext::ITER_GET] {
        b.ext(op, 1, 0, 0);
    }
    b.abc(Op::Return, 1, 2, 0);
    let p = b.finish(data("@iter_next", 1)).map_err(|e| format!("iteration hook: {e}"))?;
    Ok(Rc::new(p))
}

/// Compile `source` (the script at `path`, whose directory resolves loaded scripts) for the
/// dynamic tier. Exports every method of the main class as a global function.
pub fn compile_dynamic(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let mut rt = Runtime::new();
    let dir = Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default();
    crate::cli::setup_project(&mut rt, &dir);
    crate::bind::enter(&mut rt);
    rt.defer_static_init = true;
    let file = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let key: Rc<str> = compile::normalize_path(&file).into();
    rt.loading.push(key.clone());
    let loaded = compile::compile_script(&mut rt, &key, source);
    rt.loading.retain(|p| *p != key);
    let loaded = loaded.map_err(|e| format!("{path}: {e}"))?;
    rt.scripts.insert(key, loaded.class.clone());

    let mut plan = Plan::collect(&loaded.class)?;
    for class in 0..plan.classes.len() {
        let params = plan.classes[class].init_params.unwrap_or(0);
        let f = synthetic("GDScript::new", 1 + params, ext::NEW, class as u32, false)?;
        plan.proto_class.insert(Plan::proto_key(&f), class);
        plan.funcs.push(f);
        plan.new_funcs.push(plan.funcs.len() - 1);
    }
    for class in 0..plan.classes.len() {
        let own = plan.classes[class].methods.iter().any(|(n, _)| n == "_iter_init");
        if !own {
            plan.iter_funcs.push(None);
            continue;
        }
        let f = iteration()?;
        plan.proto_class.insert(Plan::proto_key(&f), class);
        plan.funcs.push(f);
        plan.iter_funcs.push(Some(plan.funcs.len() - 1));
    }
    let f = synthetic("GDScriptNativeClass::new", 1, ext::VMETH, NATIVE_NEW, false)?;
    plan.funcs.push(f);
    plan.native_new = Some(plan.funcs.len() - 1);
    for (index, name) in plan.callable_names.clone().iter().enumerate() {
        let label = format!("{}::{name}", crate::builtins::utility_scope(name));
        let f = synthetic(&label, 0, ext::UTIL, (index as u32) << 8 | CALLABLE_FORWARD, true)?;
        plan.funcs.push(f);
        plan.callable_funcs.push((name.clone(), plan.funcs.len() - 1));
    }
    let mut owners: Vec<(String, String)> = plan.natives.iter().map(|(n, _)| (format!("@n.{n}"), n.clone())).collect();
    for (c, k) in plan.classes.iter().enumerate() {
        if k.base.is_none() {
            owners.push((format!("@c{c}"), "RefCounted".to_owned()));
        }
    }
    for (global, name) in owners {
        let index = plan.object_names.len() as u32;
        plan.object_names.push(name);
        let f = synthetic("get_class", 1, ext::VMETH, index << 8 | OBJECT_CLASS_NAME, false)?;
        plan.receiver_funcs.insert(Plan::proto_key(&f));
        plan.funcs.push(f);
        plan.class_name_funcs.push((global, plan.funcs.len() - 1));
    }
    let f = synthetic("free", 1, ext::VMETH, OBJECT_FREE, false)?;
    plan.receiver_funcs.insert(Plan::proto_key(&f));
    plan.funcs.push(f);
    plan.free_func = Some(plan.funcs.len() - 1);
    let f = synthetic("_to_string", 1, ext::VMETH, FREED_TEXT, false)?;
    plan.receiver_funcs.insert(Plan::proto_key(&f));
    plan.funcs.push(f);
    plan.freed_text_func = Some(plan.funcs.len() - 1);
    for class in 0..plan.classes.len() {
        let cp = &plan.classes[class];
        let mut found = Vec::new();
        for (property, _, setter) in &cp.accessors {
            let has_getter = cp.accessors.iter().any(|(p, _, s)| p == property && !*s);
            if *setter && !has_getter {
                if let Some(index) = cp.fields.iter().position(|f| &*f.name == property.as_str()) {
                    found.push((property.clone(), index));
                }
            }
        }
        for (property, index) in found {
            let aux = (class as u32) << 16 | (index as u32) << 8 | RAW_GETTER;
            let f = synthetic(&property, 1, ext::VMETH, aux, false)?;
            plan.funcs.push(f);
            plan.raw_getters.push((class, property, plan.funcs.len() - 1));
        }
    }
    for (ty, t) in VALUE_TYPES.iter().enumerate() {
        let f = synthetic(VALUE_NAME, t.fields.len(), ext::VNEW, ty as u32, false)?;
        plan.funcs.push(f);
        plan.value_funcs.push(plan.funcs.len() - 1);
    }

    for (name, id) in UTILITIES {
        let params = match *name {
            "range" | "push_error" | "push_warning" => 0,
            "is_equal_approx" | "Callable" => 2,
            _ => 1,
        };
        let f = synthetic(name, params, ext::UTIL, *id, matches!(*name, "range" | "push_error" | "push_warning"))?;
        plan.funcs.push(f);
        plan.util_funcs.push((name.to_string(), plan.funcs.len() - 1));
    }
    plan.string_ctor = Some(plan.funcs.len());
    plan.funcs.push(synthetic("String", 0, ext::UTIL, STRING_NEW, true)?);
    for (name, id, params) in [("chr", STRING_CHR, 1), ("num", STRING_NUM, 2)] {
        plan.funcs.push(synthetic(name, params, ext::UTIL, id, false)?);
        plan.string_statics.push((name.to_string(), plan.funcs.len() - 1));
    }
    for id in 29..=38usize {
        let name = crate::value::vt::NAMES[id];
        let f = synthetic(name, 0, ext::UTIL, (id as u32) << 8 | PACKED_NEW, true)?;
        plan.funcs.push(f);
        plan.util_funcs.push((name.to_string(), plan.funcs.len() - 1));
    }
    for ty in 0..VALUE_TYPES.len() {
        if VALUE_TYPES[ty].shape.is_some() {
            let f = synthetic("_to_string", 1, ext::VMETH, (ty as u32) << 8 | TEXT_METHOD, false)?;
            plan.receiver_funcs.insert(Plan::proto_key(&f));
            plan.funcs.push(f);
            plan.vector_funcs.push((ty, "_to_string".to_string(), plan.funcs.len() - 1));
            if VALUE_TYPES[ty].name == "Color" {
                for (name, id, params) in [("html_is_valid", COLOR_HTML_VALID, 2), ("html", COLOR_HTML, 2), ("hex", COLOR_HEX, 2), ("from_string", COLOR_FROM_STRING, 3)] {
                    let f = synthetic(name, params, ext::VMETH, (ty as u32) << 8 | id, false)?;
                    plan.funcs.push(f);
                    plan.value_statics.push((ty, name.to_string(), plan.funcs.len() - 1));
                }
            }
            continue;
        }
    }
    for method in lumen_common::geometry::methods() {
        let Some(ty) = plan::value_type_named(method.on) else { continue };
        let params = method.args.len() + usize::from(!method.is_static);
        let aux = (plan.shape_methods.len() as u32) << 8 | SHAPE_METHOD;
        let f = synthetic(method.name, params, ext::VMETH, aux, false)?;
        plan.shape_methods.push(method);
        plan.funcs.push(f.clone());
        let index = plan.funcs.len() - 1;
        if method.is_static {
            plan.value_statics.push((ty, method.name.to_string(), index));
        } else {
            plan.receiver_funcs.insert(Plan::proto_key(&f));
            plan.vector_funcs.push((ty, method.name.to_string(), index));
        }
    }

    let mut b = Builder::<Runtime>::new(MODULE_NAME, 0, false);
    b.reserve(1);
    for f in &plan.funcs {
        b.child(f.clone());
    }
    b.ext(ext::MODULE, 0, 0, 0);
    b.abc(Op::LoadNil, 0, 0, 0);
    b.abc(Op::Return, 0, 1, 0);
    let root = Rc::new(b.finish(data(MODULE_NAME, 0)).map_err(|e| format!("module body: {e}"))?);

    let adapter = Gd { plan };
    compiler.add_dynamic(Program { lang: &rt, adapter: &adapter, roots: vec![root], entries: Vec::new() })
}
