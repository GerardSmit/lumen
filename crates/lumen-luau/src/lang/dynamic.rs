//! Luau for Lumen IR: the [`Source`] that maps the language's rules, library and extension
//! opcodes to the shared translation in `lumen_vm::ir::import`.
//!
//! Only what Luau decides lives here. Tables are maps whose fields are keys, numbers are
//! doubles, text is bytes, and metamethods are hooks. A library member the tier has no
//! intrinsic for is absent, so reading it gives nil as for any missing field.

use super::{bc, extops, Op as Core, Proto, Runtime, Value};
use std::rc::Rc;
use bc::jit::llvm::Compiler;
use bc::Insn;
use lumen_vm::aot_abi::dynamic::{self as abi, Hook, Intrinsic, NumberFormat};
use lumen_vm::aot_abi::{BYTES, ONE_BASED};
use lumen_vm::ir::import::{self, Facts, Source, Unit};
use lumen_vm::ir::{run, Args, Const, Global, Library, Op, Rules, Traits};

struct Luau {
    globals: Vec<(String, Global)>,
    chunk: String,
}

fn native(id: Intrinsic) -> Global {
    Global::Value(Const::Native(id))
}

fn functions(items: &[(&str, Intrinsic)]) -> Vec<(String, Global)> {
    items.iter().map(|&(name, id)| (name.to_owned(), native(id))).collect()
}

fn library() -> Vec<(String, Global)> {
    use Intrinsic as I;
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

fn text(p: &Proto<Runtime>, index: usize) -> Result<Vec<u8>, String> {
    match p.consts.get(index) {
        Some(Value::Str(s)) => Ok(s.as_bytes().to_vec()),
        _ => Err(format!("malformed Luau constant {index} in {}", p.name)),
    }
}

/// Private members have no name in Luau. They live under reserved keys no source name can spell.
fn private_key(kind: char, aux: u32) -> Vec<u8> {
    format!("\0{kind}{}", aux & 0xff).into_bytes()
}

/// Store a constant under `key` in the class in register `class`, skipping the closed-class checks.
fn raw_store(p: &Proto<Runtime>, class: usize, key: &[u8], value: Const) -> Vec<Op> {
    let first = usize::from(p.max_stack);
    vec![
        Op::Copy { dst: first, src: class },
        Op::Const { dst: first + 1, value: Const::Text(key.to_vec()) },
        Op::Const { dst: first + 2, value },
        Op::library(first, Intrinsic::RawSet, [first, first + 1, first + 2]),
    ]
}

fn raw_store_register(p: &Proto<Runtime>, class: usize, key: &[u8], value: usize) -> Vec<Op> {
    let first = usize::from(p.max_stack);
    vec![
        Op::Copy { dst: first, src: class },
        Op::Const { dst: first + 1, value: Const::Text(key.to_vec()) },
        Op::Copy { dst: first + 2, src: value },
        Op::library(first, Intrinsic::RawSet, [first, first + 1, first + 2]),
    ]
}

/// Raise `message` unless `object` is an instance of the class in `class`. Uses the two registers after the prototype's own.
fn instance_check(p: &Proto<Runtime>, pc: usize, object: usize, class: usize, message: &str) -> Vec<Op> {
    let (flag, text) = (usize::from(p.max_stack), usize::from(p.max_stack) + 1);
    vec![
        Op::InstanceOf { dst: flag, src: object, class },
        Op::Branch { test: flag, when: true, to: pc + 2 },
        Op::Const { dst: text, value: Const::Text(message.as_bytes().to_vec()) },
        Op::library(text, Intrinsic::Throw, [text]),
    ]
}

/// Library functions that need a compiler or function environments at run time.
const NEEDS_RUNTIME: [&[u8]; 3] = [b"loadstring", b"getfenv", b"setfenv"];

/// The register where the open result window left by the instruction before `pc` starts.
/// Luau passes a variable number of values to `SetList` through the top of the stack, and
/// the producer is always the instruction directly in front of the consumer.
fn open_window(p: &Proto<Runtime>, pc: usize) -> Result<usize, String> {
    let before = pc.checked_sub(1).and_then(|last| p.insn(p.insn_start(last)));
    match before {
        Some(i) if matches!(i.op(), Some(Core::Call | Core::CallWide)) && i.c() == 0 => Ok(i.a()),
        Some(i) if i.op() == Some(Core::Varargs) && i.b() == 0 => Ok(i.a()),
        _ => Err(format!("Luau SetList without an open value window in {}", p.name)),
    }
}

impl Luau {
    fn new(chunk: &str) -> Self {
        Self { globals: library(), chunk: chunk.to_owned() }
    }

    fn extension(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, out: &mut Unit<'_, Runtime>) -> Result<(), String> {
        let (a, b, c) = (i.a(), i.b(), i.c());
        match i.opcode() {
            extops::NEW_TABLE => out.emit(Op::New { dst: a, kind: abi::MAP, items: vec![] }),
            extops::SET_LIST => {
                if i.aux >= abi::OPEN_PACK {
                    return Err(format!("Luau table constructor index {} is too large", i.aux));
                }
                let items = if c == 0 {
                    let first = open_window(p, pc)?;
                    Args::open(b, first.checked_sub(b).ok_or("malformed Luau SetList window")?)
                } else {
                    Args::run(b, c - 1)
                };
                out.emit(Op::SetRun { on: a, at: i.aux, items });
            }
            extops::TO_STRING => out.emit(Op::library(a, Intrinsic::ToText, [b])),
            extops::GET_IMPORT => {
                let first = i.aux as usize;
                let path = (1..=c).map(|n| text(p, first + n)).collect::<Result<Vec<_>, _>>()?;
                if path.is_empty() {
                    return Err(format!("malformed Luau import in {}", p.name));
                }
                if path.len() == 1 && NEEDS_RUNTIME.contains(&path[0].as_slice()) {
                    let guarded = p.insn(pc + 2).is_some_and(|next| {
                        matches!(next.op(), Some(Core::JumpIf | Core::JumpIfNot | Core::Not | Core::JumpIfEq | Core::JumpIfNe))
                    });
                    if !guarded {
                        let message = format!(
                            "`{}` needs a compiler or function environments at run time, which the standalone tier does not have",
                            String::from_utf8_lossy(&path[0])
                        );
                        out.emit(Op::Const { dst: a, value: Const::Text(message.into_bytes()) });
                        out.emit(Op::library(a, Intrinsic::Throw, [a]));
                        return Ok(());
                    }
                }
                out.emit(match path[0].as_slice() {
                    b"_G" | b"shared" => Op::library(a, Intrinsic::Globals, []),
                    root => Op::GetGlobal { dst: a, name: Const::Text(root.to_vec()), optional: false },
                });
                for name in &path[1..] {
                    out.emit(Op::GetField { dst: a, on: a, name: Const::Text(name.clone()), called: false });
                }
            }
            extops::GET_UDATA_FIELD => {
                out.emit(Op::GetField { dst: a, on: b, name: Const::Text(text(p, i.aux as usize)?), called: false });
            }
            extops::COVERAGE | extops::TRAP => {}
            extops::NEW_CLASS => {
                let Some(Value::Class(class)) = p.consts.get(i.aux as usize) else {
                    return Err(format!("malformed Luau class constant in {}", p.name));
                };
                let (name, props) = {
                    let class = crate::class::class_ref(class);
                    (class.name.as_bytes().to_vec(), class.property_names().join(&b','))
                };
                let bases = usize::from(b != usize::from(extops::NO_SUPER));
                out.emit(Op::NewClass { dst: a, name: Const::Text(name), bases: run(b, bases) });
                out.extend(raw_store(p, a, b"\0props", Const::Text(props)));
                if bases == 0 {
                    out.extend(raw_store(p, a, b"__init", Const::Native(Intrinsic::ClassInit)));
                }
            }
            extops::CLASS_METHOD => {
                let key = if b == usize::from(extops::VIS_PUBLIC) { text(p, i.aux as usize)? } else { private_key('s', i.aux) };
                out.extend(raw_store_register(p, a, &key, c));
            }
            extops::GET_PRIVATE => {
                let (kind, from) = if i.aux & extops::PRIVATE_STATIC != 0 { ('s', c) } else { ('p', b) };
                if kind == 'p' {
                    out.extend(instance_check(p, pc, b, c, "attempt to illegally access private field"));
                }
                if i.aux & extops::PRIVATE_NAMECALL != 0 {
                    out.emit(Op::Copy { dst: a + 1, src: b });
                }
                out.emit(Op::GetField { dst: a, on: from, name: Const::Text(private_key(kind, i.aux)), called: false });
            }
            extops::SET_PRIVATE => {
                out.extend(instance_check(p, pc, b, c, "attempt to assign private field of an object with a different class"));
                out.emit(Op::SetField { on: b, name: Const::Text(private_key('p', i.aux)), src: a });
            }
            op => return Err(format!("unsupported Luau extension opcode {op}")),
        }
        Ok(())
    }
}

impl Source<Runtime> for Luau {
    fn rules(&self) -> Rules {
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

    fn constant(&self, value: &Value) -> Option<Const> {
        Some(match value {
            Value::Nil => Const::Nil,
            Value::Bool(b) => Const::Bool(*b),
            Value::Num(n) => Const::Num(*n),
            Value::Str(s) => Const::Text(s.as_bytes().to_vec()),
            _ => return None,
        })
    }

    fn facts(&self, p: &Proto<Runtime>) -> Facts {
        Facts { traits: Traits { variadic: p.vararg, ..Traits::default() }, ..Facts::default() }
    }

    fn instruction(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, out: &mut Unit<'_, Runtime>) -> Result<bool, String> {
        if i.is_ext() {
            self.extension(p, pc, i, out)?;
            return Ok(true);
        }
        match i.op() {
            Some(op @ (Core::LoadK | Core::LoadKX)) => {
                let index = if op == Core::LoadK { i.du() } else { i.aux as usize };
                let Some(Value::Vector(v)) = p.consts.get(index) else { return Ok(false) };
                let first = out.regs(3);
                for (n, c) in [v.x, v.y, v.z].iter().enumerate() {
                    out.emit(Op::Const { dst: first + n, value: Const::Num(f64::from(*c)) });
                }
                out.emit(Op::library(i.a(), Intrinsic::ValueNew, [first, first + 1, first + 2]));
                Ok(true)
            }
            // Every Luau number is a double, also a small integer literal.
            Some(Core::LoadInt) => {
                out.emit(Op::Const { dst: i.a(), value: Const::Num(i.d() as f64) });
                Ok(true)
            }
            // Errors raised by the callee or the call itself report the line of the call.
            Some(op) if op.info().flags & (bc::flags::CALL | bc::flags::SLOW) != 0 || matches!(op, Core::Call | Core::CallWide | Core::TailCall) => {
                out.emit(Op::Line { line: p.line_at(pc), chunk: Const::Text(self.chunk.clone().into_bytes()) });
                out.core(pc, i)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn suspends(&self) -> bool {
        true
    }

    fn library(&self) -> Library {
        use Intrinsic as I;
        Library {
            globals: self.globals.clone(),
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
                (abi::MSG_COMPARE_SAME, "attempt to compare two {0} values"),
                (abi::MSG_INDEX, "attempt to index {0} with '{1}'"),
                (abi::MSG_STORE, "attempt to index {0} with '{1}'"),
                (abi::MSG_CONCAT, "attempt to concatenate {0} with {1}"),
                (abi::MSG_LENGTH, "attempt to get length of a {0} value"),
                (abi::MSG_NEGATE, "attempt to perform arithmetic (unm) on {0}"),
                (abi::MSG_ARGUMENT, "invalid argument #{0} to '{3}' ({1} expected, got {2})"),
                (abi::MSG_MISSING, "missing argument #{0} to '{2}' ({1} expected)"),
                (abi::MSG_DETAIL, "{0}"),
                (abi::MSG_CALL_METHOD, "attempt to call missing method '{1}' of {2}"),
            ]
            .into_iter()
            .map(|(code, template)| (code, template.to_owned()))
            .collect(),
            reflects: true,
            ..Library::default()
        }
    }
}

/// The module prologue: `pcall` and `xpcall` as ordinary bodies, so a coroutine can yield from
/// the function they call. Their frames have no line, so error levels skip them as for a C function.
fn protected_calls() -> Rc<Proto<Runtime>> {
    let mut b = bc::Builder::<Runtime>::new("pcall", 1, true);
    let catch = b.jump(Core::PushHandler, 1);
    b.abc(Core::LoadBool, 1, 1, 0);
    b.abc(Core::Move, 2, 0, 0);
    b.abc(Core::Varargs, 3, 0, 0);
    b.abc(Core::Call, 2, 0, 0);
    b.abc(Core::Return, 1, 0, 0);
    b.here(catch).expect("short branch");
    b.abc(Core::LoadBool, 0, 0, 0);
    b.abc(Core::Return, 0, 3, 0);
    b.reserve(4);
    let pcall = super::finish(b);

    let mut b = bc::Builder::<Runtime>::new("xpcall", 2, true);
    let catch = b.jump(Core::PushHandler, 2);
    b.abc(Core::LoadBool, 2, 1, 0);
    b.abc(Core::Move, 3, 0, 0);
    b.abc(Core::Varargs, 4, 0, 0);
    b.abc(Core::Call, 3, 0, 0);
    b.abc(Core::Return, 2, 0, 0);
    b.here(catch).expect("short branch");
    b.abc(Core::Move, 3, 1, 0);
    b.abc(Core::Move, 4, 2, 0);
    b.abc(Core::LoadBool, 2, 0, 0);
    b.abc(Core::Call, 3, 2, 0);
    b.abc(Core::Return, 2, 0, 0);
    b.reserve(5);
    let xpcall = super::finish(b);

    let mut b = bc::Builder::<Runtime>::new("", 0, false);
    for (name, body) in [("pcall", pcall), ("xpcall", xpcall)] {
        let child = b.child(body);
        b.closure(0, child, &[]);
        let k = b.konst(Value::str(name.as_bytes()));
        b.keyed(Core::SetGlobal, 0, 0, k);
    }
    b.abc(Core::Return, 0, 1, 0);
    b.reserve(2);
    super::finish(b)
}

/// Compile a Luau chunk for the dynamic tier. The chunk runs as the module body.
pub fn compile_dynamic(compiler: &mut Compiler, source: &[u8], path: &str) -> Result<(), String> {
    let mut rt = Runtime::new();
    let root = rt.compile_proto(source, &format!("@{path}")).map_err(|e| e.message())?;
    compiler.add_program(import::module(&Luau::new(&super::chunk_id(&format!("@{path}"))), &[protected_calls(), root], &[])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translate(source: &str) -> Result<Vec<Op>, String> {
        let mut rt = Runtime::new();
        let root = rt.compile_proto(source.as_bytes(), "=test").map_err(|e| e.message())?;
        let module = import::module(&Luau::new("test"), &[root], &[])?;
        let entry = module.init[0];
        Ok(module.functions[entry].code.iter().map(|i| i.op.clone()).collect())
    }

    #[test]
    fn constructor_runs_become_raw_stores() {
        let ops = translate("local x = ...; local t = {x, 2, x, 4}; return t").unwrap();
        assert!(ops.iter().any(|op| matches!(op, Op::New { kind, items, .. } if *kind == abi::MAP && items.is_empty())));
        assert!(ops.iter().any(|op| matches!(op, Op::SetRun { at: 1, items, .. } if !items.open && items.regs.len() == 4)));
    }

    #[test]
    fn open_constructor_run_includes_the_pack() {
        let ops = translate("local function f(...) return ... end; local x = ...; return {x, f(x)}").unwrap();
        assert!(ops.iter().any(|op| matches!(op, Op::SetRun { at: 1, items, .. } if items.open && items.regs.len() == 1)));
    }

    #[test]
    fn imports_walk_the_library_path() {
        let ops = translate("local x = ...; return math.floor(x)").unwrap();
        let at = ops.iter().position(|op| matches!(op, Op::GetGlobal { name, .. } if *name == Const::text("math"))).unwrap();
        assert!(matches!(&ops[at + 1], Op::GetField { name, .. } if *name == Const::text("floor")));
    }

    #[test]
    fn absent_names_are_not_refused() {
        assert!(translate("local x = ...; return math.noise(x)").is_ok());
        assert!(translate("return os.clock()").is_ok());
    }

    #[test]
    fn the_global_table_is_an_intrinsic() {
        let ops = translate("return _G.print").unwrap();
        assert!(ops.iter().any(|op| matches!(op, Op::Library { id: Intrinsic::Globals, .. })));
    }

    #[test]
    fn library_names_are_unique() {
        let adapter = Luau::new("test");
        let names = |items: &[(String, Global)]| {
            let mut v: Vec<_> = items.iter().map(|(n, _)| n.clone()).collect();
            v.sort();
            let before = v.len();
            v.dedup();
            assert_eq!(before, v.len());
        };
        names(&adapter.globals);
        for (_, g) in &adapter.globals {
            if let Global::Library(items) = g {
                names(items);
            }
        }
    }
}
