//! Luau for Lumen IR: the syntax tree of [`crate::parser`] written as operations of
//! [`lumen_vm::ir`]. A function is one walk over its body; a closure is another function of the
//! same module.
//!
//! What Luau decides lives here: the [`rules`], the [`library`] and how each construct becomes
//! operations (`expr`, `stmt`, `class`). Tables are maps whose fields are keys, numbers are doubles,
//! text is bytes, and metamethods are hooks.

mod class;
mod expr;
mod function;
mod stmt;
mod target;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, NumberFormat};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic::{Hook, Intrinsic};
use lumen_vm::aot_abi::{BYTES, ONE_BASED};
use lumen_vm::bytecode::Proto;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::bytecode::jit::llvm::Compiler;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{Args, Builder, Capture, Const, Global, Op, Results};
use lumen_vm::ir::{encode, FuncId, Function, Library, Module, Rules};

use crate::ast::FuncBody;
use crate::compile::{CompileError, Options, Sharing};
use crate::lang::ProtoInfo;
use crate::runtime::Runtime;
use function::Upvalues;
#[cfg(feature = "aot-dynamic")]
use function::R;

/// Library functions that need a compiler or function environments at run time.
#[cfg(feature = "aot-dynamic")]
const NEEDS_RUNTIME: [&str; 3] = ["loadstring", "getfenv", "setfenv"];
/// The names of the table of globals.
const GLOBALS: [&str; 2] = ["_G", "shared"];

/// The functions of one module, numbered as they are made.
pub(crate) struct Unit {
    pub(crate) chunk: String,
    pub(crate) shapes: crate::shape::Analysis,
    pub(crate) functions: BTreeMap<FuncId, Function>,
    /// The name of the chunk as it was given.
    pub(crate) source: String,
    /// What the bytecode keeps about the functions written in Luau.
    pub(crate) infos: BTreeMap<FuncId, ProtoInfo>,
    pub(crate) options: Options,
    /// How many classes were declared so far, and the numbers of those around the code being written.
    pub(crate) classes: u32,
    pub(crate) within: Vec<u32>,
    /// Names whose functions the runtime of the program does not have.
    pub(crate) absent: &'static [&'static str],
    /// The names of the table of globals that the program reads and does not write.
    pub(crate) tables: BTreeSet<&'static str>,
    /// The embedder registers native modules, which `require` loads.
    pub(crate) natives: bool,
}

impl Unit {
    fn new(root: &FuncBody, chunk: &str, options: Options, absent: &'static [&'static str]) -> Result<Self, String> {
        Ok(Unit {
            chunk: crate::lang::chunk_id(chunk),
            source: chunk.to_owned(),
            shapes: crate::shape::analyze(root).ok_or_else(|| crate::parser::too_deep("expression"))?,
            functions: BTreeMap::new(),
            infos: BTreeMap::new(),
            options,
            classes: 0,
            within: Vec::new(),
            absent,
            tables: BTreeSet::new(),
            natives: false,
        })
    }

    pub(crate) fn add(&mut self, f: Function) -> FuncId {
        let id = self.functions.len();
        self.functions.insert(id, f);
        id
    }
}

#[cfg(feature = "aot-dynamic")]
/// Compile a Luau chunk for the dynamic tier. The chunk runs as the module body.
pub fn compile_dynamic(compiler: &mut Compiler, source: &[u8], path: &str) -> Result<(), String> {
    let chunk = format!("@{path}");
    let body = crate::parser::parse(crate::lexer::skip_shebang(source), &chunk)
        .map_err(|e| format!("{}:{}: {}", crate::lang::chunk_id(&chunk), e.line, e.msg))?;
    let natives = compiler.natives().next().is_some();
    compiler.add_program(program(&body, &chunk, natives)?)
}

#[cfg(feature = "aot-dynamic")]
fn program(root: &FuncBody, chunk: &str, natives: bool) -> Result<Module, String> {
    let mut unit = Unit::new(root, chunk, Options::default(), &NEEDS_RUNTIME)?;
    unit.natives = natives;
    let main = function::compile(&mut unit, root, chunk, Upvalues::of_chunk(root), true, Sharing::Never)?;
    let main = if root.upvals.is_empty() { main } else { unit.add(with_environment(main)?) };
    let library = chunk_library(&unit);
    let reads = |name: &str| library.globals.iter().any(|(n, _)| n == name);
    let init = prologue(&mut unit, reads)?.into_iter().chain([main]).collect();
    let mut module = Module {
        rules: rules(),
        // Only the coroutine library can suspend through an ordinary call.
        suspends: reads("coroutine"),
        library,
        init,
        ..Module::default()
    };
    module.link(unit.functions)?;
    Ok(module)
}

/// A chunk in Lumen IR, to be made into bytecode.
pub(crate) struct Lowered {
    module: Module,
    target: target::Bytecode,
}

impl Lowered {
    /// Lower a chunk, whose syntax tree is given up: that of a long one is large.
    pub(crate) fn new(root: Rc<FuncBody>, chunk: &str, options: &Options) -> Result<Lowered, CompileError> {
        lowered(root, chunk, options).map_err(|msg| {
            // What `Func::fail` says starts with the position.
            let at = msg.strip_prefix(&*crate::lang::chunk_id(chunk)).and_then(|m| m.strip_prefix(':')?.split_once(": "));
            match at.and_then(|(line, msg)| Some((line.parse().ok()?, msg))) {
                Some((line, msg)) => CompileError { line, msg: msg.into() },
                None => CompileError { line: 0, msg },
            }
        })
    }

    /// How many instructions its functions have.
    pub(crate) fn instructions(&self) -> usize {
        self.module.functions.iter().map(|f| f.code.len()).sum()
    }

    /// The bytecode of its main function.
    pub(crate) fn bytecode(mut self) -> Result<Rc<Proto<Runtime>>, CompileError> {
        self.encoded().map_err(|msg| {
            let line = msg.split_once(" registers are alive").and_then(|(at, _)| {
                at.rsplit_once(", line ")?.1.split_once(':')?.0.parse().ok()
            });
            match line {
                Some(line) => {
                    CompileError { line, msg: "Out of registers when trying to allocate 1 registers: exceeded limit 255".into() }
                }
                None => CompileError { line: 0, msg },
            }
        })
    }

    fn encoded(&mut self) -> Result<Rc<Proto<Runtime>>, String> {
        self.module.prepare_untyped()?;
        let protos = encode::module(&mut self.module, &self.target)?;
        protos.get(self.module.init[0]).cloned().ok_or_else(|| "a chunk without a main function".into())
    }
}

fn lowered(root: Rc<FuncBody>, chunk: &str, options: &Options) -> Result<Lowered, String> {
    let mut unit = Unit::new(&root, chunk, options.for_chunk(&root), &[])?;
    let main = function::compile(&mut unit, &root, chunk, Upvalues::of_chunk(&root), true, Sharing::Never)?;
    let Unit { functions, infos, .. } = unit;
    let mut module = Module {
        rules: rules(),
        suspends: true,
        // Other chunks share the globals.
        library: Library { reflects: true, ..Library::default() },
        init: vec![main],
        ..Module::default()
    };
    module.link(functions)?;
    Ok(Lowered { module, target: target::Bytecode { infos } })
}

#[cfg(feature = "aot-dynamic")]
/// A standalone chunk shares no globals with other chunks. Inspect every
/// function, including closures. A path names a global and its fields, but a
/// namespace read as a value can also be aliased, indexed or enumerated.
/// Access to the environment itself makes every global observable.
fn chunk_library(unit: &Unit) -> Library {
    let mut lib = library();
    if !unit.tables.is_empty() { return lib; }
    let mut reads = BTreeSet::new();
    let mut values = BTreeSet::new();
    for i in unit.functions.values().flat_map(|f| &f.code) {
        let (name, value) = match &i.op {
            Op::Library { id: Intrinsic::Globals | Intrinsic::NilToGlobals, .. } => return lib,
            Op::GetGlobal { name, .. } => (name, true),
            Op::GetPath { names, .. } => {
                let Some(name) = names.first() else { return lib };
                (name, names.len() == 1)
            }
            _ => continue,
        };
        let Const::Text(name) = name else { return lib };
        reads.insert(name.as_slice());
        if value { values.insert(name.as_slice()); }
    }
    // A string metatable exposes the string library. Vectors use the hidden
    // prototype for their __tostring hook, even without an explicit lookup.
    if reads.contains("getmetatable".as_bytes()) { values.insert("string".as_bytes()); }
    if reads.contains("vector".as_bytes()) { values.insert("@value".as_bytes()); }
    lib.globals.retain(|(name, _)| reads.contains(name.as_bytes()) || values.contains(name.as_bytes()));
    lib.reflects = lib.globals.iter().any(|(name, g)| matches!(g, Global::Library(_)) && values.contains(name.as_bytes()));
    lib
}

#[cfg(feature = "aot-dynamic")]
/// The globals that are code. `pcall` and `xpcall` are ordinary bodies, so a coroutine can yield from
/// the function they call. They are installed before the chunk runs.
fn prologue(unit: &mut Unit, reads: impl Fn(&str) -> bool) -> R<Option<FuncId>> {
    let mut b = Builder::new("", 0);
    let bodies = [
        ("pcall", reads("pcall").then(pcall_body)),
        ("xpcall", reads("xpcall").then(xpcall_body)),
        ("require", (unit.natives && reads("require")).then(require_body)),
    ];
    for (name, body) in bodies {
        let Some(body) = body else { continue };
        let id = unit.add(body?);
        let f = b.reg();
        b.emit(Op::Closure { dst: f, function: id, captures: Vec::new() });
        b.set_global(name, f);
    }
    for name in std::mem::take(&mut unit.tables) {
        let table = b.reg();
        b.library(table, Intrinsic::Globals, Args::none());
        b.set_global(name, table);
    }
    if b.function().code.is_empty() { return Ok(None); }
    b.ret(Args::none());
    Ok(Some(unit.add(b.finish()?)))
}

#[cfg(feature = "aot-dynamic")]
/// Calls the main function `main` of a chunk that assigns `_ENV`, the variable it captures.
fn with_environment(main: FuncId) -> R<Function> {
    let mut b = Builder::new("", 0);
    let env = b.reg();
    b.library(env, Intrinsic::Globals, Args::none());
    b.emit(Op::NewCell { dst: env, src: env });
    let f = b.reg();
    b.emit(Op::Closure { dst: f, function: main, captures: vec![Capture::Reg(env)] });
    b.call(f, f, Args::none());
    b.ret(Args::none());
    b.finish()
}

#[cfg(feature = "aot-dynamic")]
/// `require(name)`: the native module `name` the embedder registers, as a table of its functions.
fn require_body() -> R<Function> {
    const BINDING: lumen_vm::ir::Binding = lumen_vm::ir::Binding { host: "luau", records: abi::MAP, camel: false, exact_doubles: false };
    let mut b = Builder::new("require", 1);
    let module = b.reg();
    b.bound_module_of(module, 0, BINDING);
    let found = b.label();
    b.branch_nil(module, false, found);
    let parts = b.regs(3);
    b.constant(parts, Const::text("module '"));
    b.copy(parts + 1, 0);
    b.constant(parts + 2, Const::text("' not found"));
    let message = b.reg();
    b.emit(Op::Concat { dst: message, parts: vec![parts, parts + 1, parts + 2] });
    b.library(message, Intrinsic::Throw, [message]);
    b.bind(found);
    b.ret(Args::from([module]));
    b.finish()
}

#[cfg(feature = "aot-dynamic")]
/// `pcall(f, ...)`: `true, results...` or `false, error`.
fn pcall_body() -> R<Function> {
    let mut b = Builder::new("pcall", 1);
    b.function().traits.variadic = true;
    let (ok, err) = (b.reg(), b.reg());
    let caught = b.label();
    b.open_try(caught, err);
    b.constant(ok, Const::Bool(true));
    b.emit(Op::Varargs { results: Results::Open });
    b.emit(Op::Call { callee: 0, receiver: None, args: Args { regs: Vec::new(), open: true }, results: Results::Open });
    b.close_try();
    b.ret(Args { regs: vec![ok], open: true });
    b.bind(caught);
    b.constant(ok, Const::Bool(false));
    b.ret(Args::from([ok, err]));
    b.finish()
}

#[cfg(feature = "aot-dynamic")]
/// `xpcall(f, handler, ...)`: `true, results...` or `false, handler(error)`.
fn xpcall_body() -> R<Function> {
    let mut b = Builder::new("xpcall", 2);
    b.function().traits.variadic = true;
    let (ok, err, out) = (b.reg(), b.reg(), b.reg());
    let caught = b.label();
    b.open_try(caught, err);
    b.constant(ok, Const::Bool(true));
    b.emit(Op::Varargs { results: Results::Open });
    b.emit(Op::Call { callee: 0, receiver: None, args: Args { regs: Vec::new(), open: true }, results: Results::Open });
    b.close_try();
    b.ret(Args { regs: vec![ok], open: true });
    b.bind(caught);
    b.call(out, 1, [err]);
    b.constant(ok, Const::Bool(false));
    b.ret(Args::from([ok, out]));
    b.finish()
}

pub(crate) fn rules() -> Rules {
    Rules::new(ONE_BASED, BYTES, NumberFormat::Plain)
        .with_display(abi::DisplayStyle::Plain)
        .with(Rules::FIELDS_ARE_KEYS)
        .with(Rules::NUMERIC_KEYS_UNIFY)
        .with(Rules::NIL_REMOVES)
        .with(Rules::TRUE_DIVISION)
        .with(Rules::FLOOR_MOD)
        .with(Rules::TEXT_TO_NUMBER)
        .with(Rules::UNSIGNED_BITS)
        .with(Rules::DOUBLE_NUMBERS)
        .with(Rules::SOURCE_POSITIONS)
        .with(Rules::COMPONENTWISE_VALUES)
        .with(Rules::FLOAT32_VALUES)
        .with(Rules::NAMES_CALLEES)
        .with(Rules::STRICT_CONCAT)
}

#[cfg(feature = "aot-dynamic")]
pub(crate) fn library() -> Library {
    use Intrinsic as I;
    Library {
        globals: globals(),
        methods: [
            ("byte", I::TextUnitAt), ("find", I::TextPatternFind), ("format", I::TextFormatPercent),
            ("gmatch", I::TextPatternIterate), ("gsub", I::TextPatternReplace), ("len", I::Length),
            ("lower", I::TextLower), ("match", I::TextPatternMatch), ("rep", I::TextRepeat),
            ("reverse", I::TextReverse), ("split", I::TextSplit), ("sub", I::TextSliceInclusive),
            ("upper", I::TextUpper),
        ]
        .into_iter()
        .map(|(name, id)| (abi::ON_TEXT, name.to_owned(), id))
        .collect(),
        hooks: [
            (Hook::Add, "__add"), (Hook::Sub, "__sub"), (Hook::Mul, "__mul"), (Hook::Div, "__div"),
            (Hook::IDiv, "__idiv"), (Hook::Mod, "__mod"), (Hook::Pow, "__pow"), (Hook::Neg, "__unm"),
            (Hook::Eq, "__eq"), (Hook::Lt, "__lt"), (Hook::Le, "__le"), (Hook::Len, "__len"),
            (Hook::Concat, "__concat"), (Hook::GetMissing, "__index"), (Hook::SetMissing, "__newindex"),
            (Hook::Call, "__call"), (Hook::Iterate, "__iter"), (Hook::ToText, "__tostring"),
            (Hook::Protect, "__metatable"), (Hook::Weak, "__mode"), (Hook::Initialize, "__init"),
        ]
        .into_iter()
        .map(|(hook, name)| (hook, name.to_owned()))
        .collect(),
        kinds: [
            (abi::ON_NIL, "nil"), (abi::ON_BOOL, "boolean"), (abi::ON_NUMBER, "number"), (abi::ON_TEXT, "string"),
            (abi::ON_MAP, "table"), (abi::ON_LIST, "table"), (abi::ON_TUPLE, "table"), (abi::ON_OBJECT, "table"),
            (abi::ON_FUNCTION, "function"), (abi::ON_ITERATOR, "function"), (abi::ON_FIBER, "thread"), (abi::ON_BUFFER, "buffer"), (abi::ON_VALUE, "vector"), (abi::ON_OPAQUE, "userdata"), (abi::ON_CLASS, "class"),
        ]
        .into_iter()
        .map(|(kind, name)| (kind, name.to_owned()))
        .collect(),
        messages: [
            (abi::MSG_CALL, "attempt to call a {0} value"),
            (abi::MSG_ARITH, "attempt to perform arithmetic ({0}) on {1} and {2}"),
            (abi::MSG_COMPARE, "attempt to compare {0} {2} {1}"),
            (abi::MSG_COMPARE_SAME, "attempt to compare {0} {1} {0}"),
            (abi::MSG_INDEX, "attempt to index {0} with '{1}'"),
            (abi::MSG_STORE, "attempt to index {0} with '{1}'"),
            (abi::MSG_CONCAT, "attempt to concatenate {0} with {1}"),
            (abi::MSG_LENGTH, "attempt to get length of a {0} value"),
            (abi::MSG_NEGATE, "attempt to perform arithmetic (unm) on {0}"),
            (abi::MSG_ARGUMENT, "invalid argument #{0} to '{3}' ({1} expected, got {2})"),
            (abi::MSG_MISSING, "missing argument #{0} to '{2}' ({1} expected)"),
            (abi::MSG_DETAIL, "{0}"),
            (abi::MSG_PRIVATE_GET, "attempt to illegally access private field"),
            (abi::MSG_PRIVATE_SET, "attempt to assign private field of an object with a different class"),
            (abi::MSG_CALL_METHOD, "attempt to call missing method '{1}' of {2}"),
        ]
        .into_iter()
        .map(|(code, template)| (code, template.to_owned()))
        .collect(),
        reflects: true,
        ..Library::default()
    }
}

#[cfg(feature = "aot-dynamic")]
fn globals() -> Vec<(String, Global)> {
    use Intrinsic as I;
    let native = |id: Intrinsic| Global::Value(Const::Native(id));
    let functions = |items: &[(&str, Intrinsic)]| -> Vec<(String, Global)> {
        items.iter().map(|&(name, id)| (name.to_owned(), native(id))).collect()
    };
    let mut base = functions(&[
        ("print", I::PrintTabs), ("assert", I::Assert), ("error", I::Throw),
        ("pcall", I::ProtectedCall), ("xpcall", I::ProtectedCallWith), ("select", I::Select),
        ("type", I::TypeName), ("typeof", I::TypeName), ("tostring", I::ToText), ("tonumber", I::ToNumber),
        ("rawget", I::RawGet), ("rawset", I::RawSet), ("rawequal", I::RawEqual), ("rawlen", I::RawLength),
        ("setmetatable", I::SetMetatable), ("getmetatable", I::GetMetatable),
        ("ipairs", I::IndexedPairs), ("pairs", I::Pairs), ("next", I::Next),
        ("unpack", I::ListUnpack), ("collectgarbage", I::Collect), ("gcinfo", I::HeapKilobytes), ("newproxy", I::NewProxy), ("getfenv", I::Unavailable),
        ("setfenv", I::Unavailable), ("loadstring", I::Unavailable), ("require", I::Unavailable),
    ]);
    base.push(("_VERSION".into(), Global::Value(Const::Text(b"Luau".to_vec()))));

    let mut math = functions(&[
        ("abs", I::Abs), ("acos", I::Acos), ("asin", I::Asin), ("atan", I::Atan), ("atan2", I::Atan2),
        ("ceil", I::Ceil), ("clamp", I::Clamp), ("cos", I::Cos), ("cosh", I::Cosh), ("exp", I::Exp),
        ("floor", I::Floor), ("fmod", I::Fmod), ("frexp", I::Frexp), ("isfinite", I::IsFinite),
        ("isnan", I::IsNan), ("ldexp", I::Ldexp), ("lerp", I::Lerp), ("log", I::Log), ("log10", I::Log10),
        ("isinf", I::IsInfinite), ("map", I::Remap), ("max", I::Max), ("min", I::Min), ("modf", I::SplitWhole), ("pow", I::Pow), ("round", I::RoundAway), ("deg", I::Degrees), ("rad", I::Radians),
        ("random", I::RandomNext), ("randomseed", I::RandomSeed),
        ("sign", I::Sign), ("sin", I::Sin), ("sinh", I::Sinh), ("sqrt", I::Sqrt), ("tan", I::Tan),
        ("tanh", I::Tanh),
    ]);
    for (name, value) in [
        ("pi", std::f64::consts::PI), ("huge", f64::INFINITY), ("nan", f64::NAN), ("e", std::f64::consts::E),
        ("phi", 1.618_033_988_749_895), ("sqrt2", std::f64::consts::SQRT_2), ("tau", std::f64::consts::TAU),
    ] {
        math.push((name.into(), Global::Value(Const::Num(value))));
    }

    let string = functions(&[
        ("byte", I::TextUnitAt), ("char", I::TextFromUnits), ("find", I::TextPatternFind),
        ("format", I::TextFormatPercent), ("gmatch", I::TextPatternIterate), ("gsub", I::TextPatternReplace),
        ("len", I::Length), ("lower", I::TextLower), ("match", I::TextPatternMatch), ("rep", I::TextRepeat),
        ("reverse", I::TextReverse), ("split", I::TextSplit), ("sub", I::TextSliceInclusive),
        ("upper", I::TextUpper), ("pack", I::BinaryPack), ("packsize", I::BinarySize),
        ("unpack", I::BinaryUnpack),
    ]);
    let table = functions(&[
        ("foreach", I::MapVisit), ("foreachi", I::MapVisitSequence), ("maxn", I::MapMaxIndex), ("clear", I::MapClear), ("create", I::ListCreate), ("move", I::ListMove), ("clone", I::MapCopy), ("concat", I::TextJoin), ("find", I::ListIndexOf),
        ("freeze", I::Freeze), ("getn", I::Length), ("insert", I::ListInsert), ("isfrozen", I::IsFrozen),
        ("pack", I::ListPack), ("remove", I::ListRemoveAt), ("sort", I::ListSort), ("unpack", I::ListUnpack),
    ]);
    let bit32 = functions(&[
        ("band", I::BitAnd), ("bor", I::BitOr), ("bxor", I::BitXor), ("bnot", I::BitNot),
        ("lshift", I::BitShiftLeft), ("rshift", I::BitShiftRight), ("arshift", I::BitArithmeticShiftRight),
        ("countlz", I::BitCountLeadingZeros), ("countrz", I::BitCountTrailingZeros), ("btest", I::BitTest),
        ("extract", I::BitExtract), ("replace", I::BitReplace), ("lrotate", I::BitRotateLeft),
        ("rrotate", I::BitRotateRight), ("byteswap", I::BitByteSwap),
    ]);
    let coroutine = functions(&[
        ("create", I::CoroutineCreate), ("resume", I::CoroutineResume), ("wrap", I::CoroutineWrap),
        ("status", I::CoroutineStatus), ("running", I::CoroutineRunning), ("yield", I::CoroutineYield),
        ("isyieldable", I::CoroutineIsYieldable), ("close", I::CoroutineClose),
    ]);

    let mut utf8 = functions(&[
        ("char", I::Utf8Char), ("codes", I::Utf8Codes), ("codepoint", I::Utf8CodePoint), ("len", I::Utf8Length), ("offset", I::Utf8Offset),
    ]);
    utf8.push(("charpattern".into(), Global::Value(Const::Text(b"[\0-\x7F\xC2-\xF4][\x80-\xBF]*".to_vec()))));
    let os = functions(&[
        ("clock", I::ClockMonotonic), ("time", I::ClockWall), ("date", I::DateParts), ("difftime", I::DateDifference),
    ]);
    let buffer = functions(&[
        ("create", I::BufferNew), ("fromstring", I::BufferFromText), ("tostring", I::BufferToText), ("len", I::BufferLength),
        ("copy", I::BufferCopy), ("fill", I::BufferFill), ("readstring", I::BufferToText), ("writestring", I::BufferWriteText),
        ("readbits", I::BufferReadBits), ("writebits", I::BufferWriteBits),
        ("readi8", I::BufferReadI8), ("readu8", I::BufferReadU8), ("readi16", I::BufferReadI16), ("readu16", I::BufferReadU16),
        ("readi32", I::BufferReadI32), ("readu32", I::BufferReadU32), ("readf32", I::BufferReadF32), ("readf64", I::BufferReadF64),
        ("writei8", I::BufferWriteI8), ("writeu8", I::BufferWriteU8), ("writei16", I::BufferWriteI16), ("writeu16", I::BufferWriteU16),
        ("writei32", I::BufferWriteI32), ("writeu32", I::BufferWriteU32), ("writef32", I::BufferWriteF32), ("writef64", I::BufferWriteF64),
    ]);
    let vector = functions(&[
        ("create", I::ValueNew), ("magnitude", I::ValueMagnitude), ("normalize", I::ValueNormalize),
        ("cross", I::ValueCross), ("dot", I::ValueDot), ("angle", I::ValueAngle),
        ("floor", I::ValueFloor), ("ceil", I::ValueCeil), ("abs", I::ValueAbs), ("sign", I::ValueSign),
        ("min", I::ValueMin), ("max", I::ValueMax), ("clamp", I::ValueClamp),
    ]);
    base.push(("@value".into(), Global::Library(functions(&[("__tostring", I::ValueJoin)]))));
    let class = functions(&[("isinstance", I::ClassIsInstance), ("classof", I::ClassOf)]);
    let debug = functions(&[("traceback", I::Unavailable), ("info", I::Unavailable)]);

    for (name, members) in [
        ("utf8", utf8), ("buffer", buffer), ("vector", vector), ("class", class), ("os", os), ("debug", debug), ("math", math), ("string", string), ("table", table), ("bit32", bit32), ("coroutine", coroutine),
    ] {
        base.push((name.into(), Global::Library(members)));
    }
    base
}

#[cfg(all(test, feature = "aot-dynamic"))]
mod tests {
    use super::*;
    use lumen_vm::ir::Op;

    fn translate(source: &str) -> Result<Module, String> {
        let body = crate::parser::parse(source.as_bytes(), "=test").map_err(|e| e.msg)?;
        program(&body, "=test", false)
    }

    fn main_ops(m: &Module) -> Vec<Op> {
        m.functions[*m.init.last().unwrap()].code.iter().map(|i| i.op.clone()).collect()
    }

    #[test]
    fn constructor_runs_become_one_store() {
        let ops = main_ops(&translate("local x = ...; local t = {x, 2, x, 4}; return t").unwrap());
        assert!(ops.iter().any(|op| matches!(op, Op::NewSized { kind: abi::MAP, .. })));
        assert!(ops.iter().any(|op| matches!(op, Op::SetRun { at: 1, items, .. } if !items.open && items.regs.len() == 4)));
    }

    #[test]
    fn open_constructor_run_includes_the_values() {
        let ops = main_ops(&translate("local function f(...) return ... end; local x = ...; return {x, f(x)}").unwrap());
        assert!(ops.iter().any(|op| matches!(op, Op::SetRun { at: 1, items, .. } if items.open && items.regs.len() == 1)));
    }

    fn names(m: &Module) -> BTreeSet<&str> {
        m.library.globals.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn direct_imports_only_keep_the_globals_the_chunk_reads() {
        let m = translate("local log = print; log('math', 'pcall', 'coroutine', ...)").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["print"]));
        assert!(!m.library.reflects && !m.suspends);
        assert_eq!((m.init.len(), m.functions.len()), (1, 1));
        let m = translate("return function(x) return math.floor(x) end").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["math"]));
        assert!(!m.library.reflects && !m.suspends);
    }

    #[test]
    fn aliases_rebinding_and_computed_members_keep_observable_bindings() {
        let m = translate("local old = print; print = ...; old(print)").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["print"]));
        assert!(main_ops(&m).iter().any(|op| matches!(op, Op::SetGlobal { name, .. } if name == &Const::text("print"))));
        let m = translate("local t = math; return t[...]").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["math"]));
        assert!(m.library.reflects && !m.suspends);
        let m = translate("return getmetatable(''), vector.create(1, 2, 3)").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["getmetatable", "string", "vector", "@value"]));
        assert!(m.library.reflects);
    }

    #[test]
    fn protected_calls_and_coroutines_are_independent() {
        let m = translate("local run = pcall; return run(...)").unwrap();
        assert_eq!(names(&m), BTreeSet::from(["pcall"]));
        assert!(!m.suspends);
        assert_eq!((m.init.len(), m.functions.len()), (2, 3));
        let m = translate("local co = coroutine; return function() co.yield(1) end").unwrap();
        assert!(m.suspends);
        assert_eq!(m.init.len(), 1);
    }

    #[test]
    fn native_registration_only_installs_require_when_observable() {
        for (source, needed) in [("return 'require'", false), ("local load = require; return load(...)", true), ("return _G", true)] {
            let body = crate::parser::parse(source.as_bytes(), "=test").unwrap();
            let m = program(&body, "=test", true).unwrap();
            assert_eq!(m.functions.iter().any(|f| f.name == "require"), needed, "{source}");
        }
    }

    #[test]
    fn observing_the_environment_keeps_all_globals_and_their_bodies() {
        for source in ["return _G[...]", "return shared[...]", "return _ENV"] {
            let m = translate(source).unwrap();
            assert!(m.library.reflects && m.suspends, "{source}");
            assert_eq!(m.library.globals.len(), globals().len());
            assert_eq!(m.init.len(), 2);
        }
    }

    #[test]
    fn imports_walk_the_library_path() {
        let ops = main_ops(&translate("local x = ...; return math.floor(x)").unwrap());
        let path = [Const::text("math"), Const::text("floor")];
        assert!(ops.iter().any(|op| matches!(op, Op::GetPath { names, .. } if *names == path)));
    }

    #[test]
    fn absent_names_are_not_refused() {
        assert!(translate("local x = ...; return math.noise(x)").is_ok());
        assert!(translate("return os.clock()").is_ok());
    }

    #[test]
    fn the_global_table_is_an_intrinsic() {
        let m = translate("return _G.print").unwrap();
        assert!(m.functions[m.init[0]].code.iter().map(|i| &i.op).any(|op| matches!(op, Op::Library { id: Intrinsic::Globals, .. })));
    }

    #[test]
    fn goto_jumps_forth_and_back() {
        let mut m = translate("local n = ...; ::top:: n -= 1; if n > 9 then goto top end; do goto out end; n = 5; ::out:: return n").unwrap();
        let code = &m.functions[*m.init.last().unwrap()].code;
        let to: Vec<(usize, usize)> = code.iter().enumerate().filter_map(|(at, i)| match i.op {
            Op::Jump { to } => Some((at, to)),
            _ => None,
        }).collect();
        assert!(to.iter().any(|&(at, to)| to < at) && to.iter().any(|&(at, to)| to > at), "{to:?}");
        m.prepare().unwrap();
        m.check().unwrap();
    }

    #[test]
    fn names_are_fields_of_an_environment_of_their_own() {
        let mut m = translate("local function f(_ENV) return print, math.floor end; return f").unwrap();
        let ops: Vec<&Op> = m.functions.iter().flat_map(|f| &f.code).map(|i| &i.op).collect();
        assert!(!ops.iter().any(|op| matches!(op, Op::GetPath { .. })));
        m.prepare().unwrap();
        m.check().unwrap();
    }

    #[test]
    fn library_names_are_unique() {
        let names = |items: &[(String, Global)]| {
            let mut v: Vec<_> = items.iter().map(|(n, _)| n.clone()).collect();
            v.sort();
            let before = v.len();
            v.dedup();
            assert_eq!(before, v.len());
        };
        let top = globals();
        names(&top);
        for (_, g) in &top {
            if let Global::Library(items) = g {
                names(items);
            }
        }
    }
}
