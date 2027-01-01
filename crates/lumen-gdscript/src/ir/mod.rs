//! GDScript on the dynamic tier: the syntax tree of a script, and of the scripts it loads, becomes
//! one Lumen IR module. Every class, method, lambda and static initializer is a function of it;
//! the module body defines the classes with the shared class services and runs the main class's
//! entry methods.

pub(crate) mod bytecode;
mod call;
mod class;
mod expr;
mod fold;
mod function;
mod library;
mod plan;
mod stmt;
mod synth;
mod target;
mod value;

use std::collections::BTreeMap;
#[cfg(feature = "aot-dynamic")]
use std::path::Path;
use std::rc::Rc;

use lumen_bind::signature;

#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic::Hook;
use lumen_vm::aot_abi::dynamic::{DisplayStyle, NumberFormat, Rules};
use lumen_vm::aot_abi::{CODE_POINTS, FROM_END};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::bytecode::jit::llvm::Compiler;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{Library, Module};
use lumen_vm::ir::{Builder, Function, FuncId, Layout, LayoutId, Type};

use crate::ast::Lit;
use crate::runtime::Runtime;
use function::Body;
use plan::{Plan, Ty};

/// The `lumen_bind` host name native modules are named and exposed by.
pub(super) const HOST: &str = <crate::bind::Gd as lumen_bind::Host>::NAME;

pub(super) const UTILITIES: &[(&str, u32)] = &[("floori", 0), ("ceili", 1), ("roundi", 2), ("typeof", 3), ("range", 4), ("is_zero_approx", 5), ("is_equal_approx", 6), ("Callable", 7), ("is_instance_valid", 8), ("push_error", 10), ("push_warning", 11)];

pub use function::{always_returns, contains_await};
pub(crate) use bytecode::{compile as compile_bytecode, Script};

/// Added to a type number in `Convert` when the value is converted to that type of the runtime.
pub const TYPED_CONVERSION: u32 = 1 << 16;

/// Added to the number of a native class in `Lower::natives` in `Convert` when the value must be
/// an instance of that class, or null.
pub const CLASS_CONVERSION: u32 = 1 << 17;

/// What the bytecode keeps of a function that the module does not say: the arguments it declares and
/// whether it can suspend.
#[derive(Clone, Debug)]
pub struct FnInfo {
    pub nuser: u32,
    pub required: u32,
    pub rest: bool,
    pub coroutine: bool,
    pub is_static: bool,
}

/// What a frontend needs from the functions of one module while it writes them.
pub struct Lower<'r> {
    pub rt: &'r mut Runtime,
    pub plan: Plan,
    /// The functions being written, innermost last.
    pub bodies: Vec<Body>,
    /// Finished functions, by the number that closures and `init` refer to them with.
    pub funcs: BTreeMap<FuncId, Function>,
    next: FuncId,
    pub layouts: Vec<Layout>,
    /// The layout of each class of the plan.
    pub layout_of: Vec<LayoutId>,
    /// The native classes the functions refer to, by name.
    pub natives: Vec<String>,
    /// The start of the name of the global that holds each class of the plan.
    pub class_prefix: String,
    /// Whether a call binds the rest array and the number of arguments into registers after the
    /// parameters, and a default is code that compares that number.
    pub counted: bool,
    /// Packed arrays are values of their own, made by their constructors, and not lists.
    pub packed_values: bool,
    /// Every store to a static member converts to the type it declares, also one through a variable
    /// that holds the class.
    pub converts_statics: bool,
    /// A function that fails returns null to its caller, as the end of its body does.
    pub recovers: bool,
    /// The native modules the functions name, by the name of their global.
    pub used_modules: Vec<String>,
    /// A utility function used as a value is a callable that knows its name.
    pub named_callables: bool,
    pub infos: BTreeMap<FuncId, FnInfo>,
}

pub fn rules() -> Rules {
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
        .with(Rules::UNPARSABLE_IS_ZERO)
        .with(Rules::BOOL_CONVERTS)
        .with(Rules::FIELDS_KEEP_KIND)
        .with(Rules::COMPLETION_RESUMES)
}

#[cfg(feature = "aot-dynamic")]
fn library() -> Library {
    use lumen_vm::aot_abi::dynamic as abi;
    Library {
        globals: library::globals(),
        methods: library::methods().into_iter().map(|(kind, name, id)| (kind, name.to_string(), id)).collect(),
        hooks: vec![(Hook::ToText, "_to_string".into()), (Hook::Next, class::ITER_NEXT.into())],
        kinds: vec![
            (abi::ON_TEXT, "String".into()),
            (abi::ON_LIST, "Array".into()),
            (abi::ON_MAP, "Dictionary".into()),
            (abi::ON_FUNCTION, "Callable".into()),
            (abi::ON_NUMBER, "float".into()),
            (abi::ON_BOOL, "bool".into()),
            (abi::ON_OBJECT, "Object".into()),
            (abi::ON_INTEGER, "int".into()),
            (abi::ON_NIL, "<null>".into()),
        ],
        messages: vec![
            (abi::MSG_CALL_METHOD, "Invalid call. Nonexistent function '{1}' in base '{2}'.".into()),
            (abi::MSG_ARITH, "Invalid operands '{1}' and '{2}' in operator '{0}'.".into()),
            (abi::MSG_FIELD, "Invalid access to property or key '{1}' on a base object of type '{0}'.".into()),
            (abi::MSG_INDEX, "Invalid access to property or key '{1}' on a base object of type '{0}'.".into()),
            (abi::MSG_KEY, "Invalid access to property or key {0} on a base object of type 'Dictionary'.".into()),
            (abi::MSG_STORE, "Invalid assignment of property or key '{1}' on a base object of type '{0}'.".into()),
            (abi::MSG_NAME, "Identifier \"{0}\" not declared in the current scope.".into()),
        ],
        ..Library::default()
    }
}

impl<'r> Lower<'r> {
    fn new(rt: &'r mut Runtime, plan: Plan) -> Self {
        Lower {
            rt,
            plan,
            bodies: Vec::new(),
            funcs: BTreeMap::new(),
            next: 0,
            layouts: Vec::new(),
            layout_of: Vec::new(),
            natives: Vec::new(),
            class_prefix: "@c".into(),
            counted: false,
            packed_values: false,
            converts_statics: false,
            recovers: false,
            named_callables: false,
            used_modules: Vec::new(),
            infos: BTreeMap::new(),
        }
    }

    /// The name of the global that holds class `c` of the plan.
    pub fn class_global(&self, c: usize) -> String {
        format!("{}{c}", self.class_prefix)
    }

    /// The global holding native class `name`, which the module body defines.
    pub fn native_global(&mut self, name: &str) -> String {
        if !self.natives.iter().any(|n| n == name) {
            self.natives.push(name.to_owned());
        }
        format!("@n.{name}")
    }

    /// The native module whose global is `name`.
    pub fn native_module(&self, name: &str) -> Option<Rc<signature::Module>> {
        self.rt.modules.iter().find(|m| m.name_for(HOST) == name).cloned()
    }

    /// Note that the functions name the native module whose global is `name`.
    pub fn use_module(&mut self, name: &str) {
        if !self.used_modules.iter().any(|n| n == name) {
            self.used_modules.push(name.to_owned());
        }
    }

    /// Reserve the number of a function that is written later.
    pub fn reserve(&mut self) -> FuncId {
        self.next += 1;
        self.next - 1
    }

    pub fn finish_function(&mut self, id: FuncId, f: Function) {
        self.funcs.insert(id, f);
    }

    /// Store a finished body as a new function, and return its number.
    pub fn end_body(&mut self) -> Result<FuncId, String> {
        let body = self.bodies.pop().ok_or("no function is being written")?;
        let f = body.b.finish()?;
        let id = self.reserve();
        self.funcs.insert(id, f);
        Ok(id)
    }

    pub fn body(&mut self) -> &mut Body {
        self.bodies.last_mut().expect("a function is being written")
    }

    pub fn b(&mut self) -> &mut Builder {
        &mut self.body().b
    }

    /// The IR type of a declared type, when the layout of its class is known.
    pub fn ir_type(&self, ty: &Ty) -> Type {
        match ty {
            Ty::Builtin(id) => match *id {
                crate::value::vt::BOOL => Type::Bool,
                crate::value::vt::INT => Type::Int,
                crate::value::vt::FLOAT => Type::Num,
                crate::value::vt::STRING | crate::value::vt::STRING_NAME | crate::value::vt::NODE_PATH => Type::Text,
                _ => Type::Any,
            },
            Ty::Enum => Type::Int,
            Ty::Class(c) => self.layout_of.get(*c).map_or(Type::Any, |&l| Type::Object(l)),
            _ => Type::Any,
        }
    }

    /// An error at `line`, in the words the runtime uses for analyzer errors.
    pub fn error(line: u32, msg: impl AsRef<str>) -> String {
        format!("line {line}: {}", msg.as_ref())
    }
}

/// The IR constant of a literal, when it is one.
pub fn literal(l: &Lit) -> Option<lumen_vm::ir::Const> {
    use lumen_vm::ir::Const;
    Some(match l {
        Lit::Null => Const::Nil,
        Lit::Bool(b) => Const::Bool(*b),
        Lit::Int(i) => Const::Int(*i),
        Lit::Float(f) => Const::Num(*f),
        Lit::Str(s) => Const::text(s),
        Lit::StrName(_) | Lit::NodePath(_) => return None,
    })
}

/// Compile `source` (the script at `path`, whose directory resolves loaded scripts) for the
/// dynamic tier. Publish the main class's methods when the host requests exports.
#[cfg(feature = "aot-dynamic")]
pub fn compile_dynamic(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let mut rt = Runtime::new();
    let dir = Path::new(path).parent().map(Path::to_path_buf).unwrap_or_default();
    crate::cli::setup_project(&mut rt, &dir, &lumen_os::access::Files::host());
    crate::bind::enter(&mut rt);
    for (name, text) in compiler.native_signatures() {
        let module = signature::Module::parse_named(name, text, HOST).map_err(|e| format!("{path}: {e}"))?;
        rt.modules.push(Rc::new(module));
    }
    let parsed = crate::parser::parse(source).map_err(|e| format!("{path}: line {}: {}", e.line, e.msg))?;
    let file = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let key = crate::compile::normalize_path(&file);
    let plan = Plan::collect(&mut rt, &parsed.class, &key).map_err(|e| format!("{path}: {e}"))?;
    let mut lower = Lower::new(&mut rt, plan);
    let publish = compiler.requested_exports().next().is_some();
    let init = lower.module_body(publish).map_err(|e| format!("{path}: {e}"))?;
    let mut module = Module {
        rules: rules(),
        init: vec![init],
        // Await is the only suspension operation emitted by this frontend.
        suspends: !lower.used_modules.is_empty() || lower.funcs.values().any(|f| {
            f.code.iter().any(|i| matches!(i.op, lumen_vm::ir::Op::Await { .. }))
        }),
        library: library(),
        layouts: std::mem::take(&mut lower.layouts),
        ..Module::default()
    };
    module.link(std::mem::take(&mut lower.funcs))?;
    compiler.add_program(module)
}
