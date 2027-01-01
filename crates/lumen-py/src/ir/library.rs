//! What the dynamic tier knows by name: globals, methods of the built-in kinds, the spelling of
//! hooks and kind names, and the error classes.
use lumen_vm::aot_abi::dynamic::{self as abi, Hook, Intrinsic as I};
use lumen_vm::aot_abi::{ALLOCATION, BOUNDS, ENCODING, MISSING, TYPE};
use lumen_vm::ir::{Const, Global};

/// Exception classes, bases first. Each is also the class of a runtime error code.
const CLASSES: &[(&str, Option<&str>)] = &[
    ("object", None),
    ("type", Some("object")),
    ("BaseException", Some("object")),
    ("Exception", Some("BaseException")),
    ("SystemExit", Some("BaseException")),
    ("KeyboardInterrupt", Some("BaseException")),
    ("GeneratorExit", Some("BaseException")),
    ("ArithmeticError", Some("Exception")),
    ("OverflowError", Some("ArithmeticError")),
    ("ZeroDivisionError", Some("ArithmeticError")),
    ("FloatingPointError", Some("ArithmeticError")),
    ("AssertionError", Some("Exception")),
    ("AttributeError", Some("Exception")),
    ("EOFError", Some("Exception")),
    ("ImportError", Some("Exception")),
    ("ModuleNotFoundError", Some("ImportError")),
    ("LookupError", Some("Exception")),
    ("IndexError", Some("LookupError")),
    ("KeyError", Some("LookupError")),
    ("MemoryError", Some("Exception")),
    ("NameError", Some("Exception")),
    ("UnboundLocalError", Some("NameError")),
    ("OSError", Some("Exception")),
    ("RuntimeError", Some("Exception")),
    ("NotImplementedError", Some("RuntimeError")),
    ("RecursionError", Some("RuntimeError")),
    ("StopIteration", Some("Exception")),
    ("StopAsyncIteration", Some("Exception")),
    ("TypeError", Some("Exception")),
    ("ValueError", Some("Exception")),
    ("UnicodeError", Some("ValueError")),
    ("UnicodeDecodeError", Some("UnicodeError")),
    ("UnicodeEncodeError", Some("UnicodeError")),
    ("UnicodeTranslateError", Some("UnicodeError")),
    ("BufferError", Some("Exception")),
    ("ReferenceError", Some("Exception")),
    ("SystemError", Some("Exception")),
    ("SyntaxError", Some("Exception")),
    ("IndentationError", Some("SyntaxError")),
    ("TabError", Some("IndentationError")),
    ("ConnectionError", Some("OSError")),
    ("BrokenPipeError", Some("ConnectionError")),
    ("ConnectionAbortedError", Some("ConnectionError")),
    ("ConnectionRefusedError", Some("ConnectionError")),
    ("ConnectionResetError", Some("ConnectionError")),
    ("BlockingIOError", Some("OSError")),
    ("ChildProcessError", Some("OSError")),
    ("FileExistsError", Some("OSError")),
    ("FileNotFoundError", Some("OSError")),
    ("InterruptedError", Some("OSError")),
    ("IsADirectoryError", Some("OSError")),
    ("NotADirectoryError", Some("OSError")),
    ("PermissionError", Some("OSError")),
    ("ProcessLookupError", Some("OSError")),
    ("TimeoutError", Some("OSError")),
    ("PythonFinalizationError", Some("RuntimeError")),
    ("Warning", Some("Exception")),
    ("UserWarning", Some("Warning")),
    ("DeprecationWarning", Some("Warning")),
    ("PendingDeprecationWarning", Some("Warning")),
    ("SyntaxWarning", Some("Warning")),
    ("RuntimeWarning", Some("Warning")),
    ("FutureWarning", Some("Warning")),
    ("ImportWarning", Some("Warning")),
    ("UnicodeWarning", Some("Warning")),
    ("BytesWarning", Some("Warning")),
    ("ResourceWarning", Some("Warning")),
    ("EncodingWarning", Some("Warning")),
];

/// Built-ins that are one intrinsic. Those that need Python's argument handling are defined by
/// the prelude instead.
const NATIVES: &[(&str, I)] = &[
    ("len", I::Length),
    ("_range_iter", I::Range),
    ("enumerate", I::Enumerate),
    ("__zip", I::Zip),
    ("__map", I::Map),
    ("filter", I::Filter),
    ("reversed", I::Reversed),
    ("any", I::Any),
    ("all", I::All),
    ("abs", I::Abs),
    ("pow", I::Pow),
    ("chr", I::TextFromUnits),
    ("int", I::ToInteger),
    ("float", I::ToNumber),
    ("str", I::ToText),
    ("bool", I::ToBool),
    ("list", I::ListFrom),
    ("tuple", I::ToTuple),
    ("set", I::SetFrom),
    ("frozenset", I::FrozenSetFrom),
    ("dict", I::MapFrom),
    ("getattr", I::GetAttribute),
    ("__getattr", I::GetAttribute),
    ("__hasattr", I::HasAttribute),
    ("setattr", I::SetAttribute),
    ("hasattr", I::HasAttribute),
    ("delattr", I::DeleteAttribute),
    ("_iter_native", I::Iterator),
    ("next", I::Next),
    ("repr", I::ToRepresentation),
    ("_hash_native", I::KeyHash),
    ("_sum_native", I::Sum),
    ("id", I::Identity),
    ("callable", I::IsCallable),
    // Intrinsics the prelude builds on.
    ("__write", I::Write),
    ("__print_error", I::PrintError),
    ("__typecode", I::TypeCode),
    ("__metatable", I::GetMetatable),
    ("__isinstance", I::IsInstance),
    ("__issubclass", I::IsSubclass),
    ("__codepoint", I::TextCodePointAt),
    ("__round_even", I::RoundEven),
    ("__floor", I::Floor),
    ("__ceil", I::Ceil),
    ("__truncate", I::Truncate),
    ("__sqrt", I::Sqrt),
    ("__re_build", I::RegexBuild),
    ("__re_exec", I::RegexExec),
    ("__re_all", I::RegexMatchAll),
    ("__bytes_make", I::BytesMake),
    ("__bytes_repr", I::BytesRepr),
    ("__text_encode", I::TextEncode),
    ("__bytes_decode", I::BytesDecode),
    ("__bytes_kind", I::BytesKind),
    ("__bytes_splice", I::BytesSplice),
    ("__int_to_bytes", I::IntToBytes),
    ("__int_from_bytes", I::IntFromBytes),
    ("__bytes_find", I::BytesFind),
    ("__clock_mono", I::ClockMonotonic),
    ("__clock_wall", I::ClockEpoch),
    ("__date_parts", I::DateParts),
    ("__float_bits", I::FloatBits),
    ("__float_from_bits", I::FloatFromBits),
    ("__crc32", I::Crc32),
    ("__digest", I::Digest),
    ("__decimal_op", I::DecimalOp),
    ("__adler32", I::Adler32),
    ("__zlib", I::Zlib),
    ("__bytes_codec", I::BytesCodec),
    ("__bytes_pack", I::BytesPack),
    ("__bytes_unpack", I::BytesUnpack),
    ("__binary_size", I::BinarySize),
    ("__remainder", I::Remainder),
    ("__float_hex", I::FloatHex),
    ("__float_from_hex", I::FloatFromHex),
    ("__gcd", I::Gcd),
    ("__isqrt", I::IntegerSqrt),
    ("__bit_length", I::BitLength),
    ("__expm1", I::Expm1),
    ("__nextafter", I::Nextafter),
    ("__exp2", I::Exp2),
    ("__fma", I::Fma),
    ("__log1p", I::Log1p),
    ("__asinh", I::Asinh),
    ("__acosh", I::Acosh),
    ("__atanh", I::Atanh),
    ("__copysign", I::Copysign),
    ("__erf", I::Erf),
    ("__erfc", I::Erfc),
    ("__gamma", I::Gamma),
    ("__lgamma", I::Lgamma),
    ("__fsum", I::Fsum),
    ("__sin", I::Sin),
    ("__cos", I::Cos),
    ("__tan", I::Tan),
    ("__asin", I::Asin),
    ("__acos", I::Acos),
    ("__atan", I::Atan),
    ("__atan2", I::Atan2),
    ("__exp", I::Exp),
    ("__log", I::Log),
    ("__log2", I::Log2),
    ("__log10", I::Log10),
    ("__hypot", I::Hypot),
    ("__fmod", I::Fmod),
    ("__is_nan", I::IsNan),
    ("__is_finite", I::IsFinite),
    ("__sinh", I::Sinh),
    ("__cosh", I::Cosh),
    ("__tanh", I::Tanh),
    ("__degrees", I::Degrees),
    ("__radians", I::Radians),
    ("__cbrt", I::Cbrt),
    ("__run", I::RunUntilComplete),
    ("__globals", I::Globals),
    ("__keys", I::ObjectKeys),
    ("__rawget", I::RawGet),
    ("__hasown", I::HasOwn),
    ("__bind", I::Bind),
    ("__class_name", I::ClassName),
    ("__class_chain", I::ClassChain),
    ("__rawset", I::RawSet),
    ("__delattr_native", I::DeleteAttribute),
    ("__raw_equal", I::RawEqual),
    ("__function_parts", I::FunctionParts),
    ("__cell_get", I::CellGet),
    ("__function_bound", I::FunctionBound),
    ("__function_fields", I::FunctionFields),
    ("__fiber_info", I::FiberInfo),
    ("__field_get", I::FieldGet),
    ("__field_set", I::FieldSet),
    ("__field_delete", I::FieldDelete),
    ("__field_remove", I::FieldRemove),
    ("__raw_remove", I::RawRemove),
    ("__class_create", I::ClassCreate),
    ("__class_meta", I::ClassMeta),
    ("__class_flags", I::ClassFlags),
    ("__class_rename", I::SetClassName),
    ("__cell_set", I::CellSet),
    ("__instantiate", I::Instantiate),
    ("__allocate", I::Allocate),
    ("__super_get", I::SuperGet),
    ("__object_flags", I::ObjectFlags),
    ("__ignore", I::Ignore),
    ("__fname", I::FunctionName),
    ("__arity", I::FunctionArity),
    ("__freeze", I::Freeze),
    ("__create", I::ObjectCreate),
    ("__format_pieces", I::FormatPieces),
    ("__field_split", I::FieldSplit),
    ("__mt_seed", I::TwisterSeed),
    ("__mt_next", I::TwisterNext),
    ("__mt_double", I::TwisterDouble),
    ("__mt_bits", I::TwisterBits),
    ("__iter_next", I::IteratorNext),
    ("__iter_throw", I::IteratorThrow),
    ("__iter_return", I::IteratorReturn),
    ("__typed_new", I::TypedNew),
    ("__typed_from", I::TypedFrom),
    ("__typed_cast", I::TypedCast),
    ("__typed_compare", I::TypedCompare),
    ("__json_parse", I::JsonParse),
    ("__json_stringify", I::JsonStringify),
];

/// Try resolving a closed module against the native builtins alone. The
/// prelude supplies wrappers, classes and mutable globals. Keep it whenever
/// a binding escapes, a call needs a wrapper or an object protocol can run.
pub(super) fn without_prelude(
    functions: &std::collections::BTreeMap<super::FuncId, super::Function>, entry: super::FuncId,
) -> Option<super::Program> {
    use lumen_vm::ir::{infer, Number, Op, Type};
    // Nested user functions require closure or namespace setup. Avoid a
    // speculative copy and optimization of the whole graph in that case.
    if functions.len() != 1 { return None; }
    let mut program = super::Program {
        rules: super::rules(), usual: Number::Int, init: vec![entry],
        library: super::ir_library(false), ..Default::default()
    };
    // Default positional print uses the runtime's ordinary space and newline
    // separators. Keywords, file objects and custom str require the wrapper.
    program.library.globals.push(("print".into(), Global::Value(Const::Native(I::Print))));
    program.link(functions.clone()).ok()?;
    program.prepare().ok()?;
    program.resolve_library();
    let types = infer::module(&program);
    for (f, types) in program.functions.iter().zip(types) {
        for (pc, inst) in f.code.iter().enumerate() {
            match &inst.op {
                Op::Nop | Op::Line { .. } | Op::Copy { .. } | Op::Release { .. } | Op::Clear { .. }
                | Op::Jump { .. } | Op::Return { .. } | Op::Compare { .. } | Op::BranchCompare { .. }
                | Op::Binary { .. } | Op::Negate { .. } | Op::Invert { .. } => {}
                Op::Const { value, .. } if infer::const_type(value).is_some() => {}
                Op::Library { id: I::Print, args, .. }
                    if args.iter().all(|&r| matches!(types.get(pc, r), Type::Text | Type::Int | Type::Bool)) => {}
                Op::Library { id: I::Abs, args, .. } if args.len() == 1
                    && matches!(types.get(pc, args[0]), Type::Int | Type::Num) => {}
                _ => return None,
            }
        }
    }
    Some(program)
}

pub(super) fn globals() -> Vec<(String, Global)> {
    let mut out: Vec<(String, Global)> = Vec::new();
    for &(name, base) in CLASSES {
        out.push((name.into(), Global::ErrorClass { base: base.map(Into::into) }));
    }
    for &(name, id) in NATIVES {
        out.push((name.into(), Global::Value(Const::Native(id))));
    }
    out.push(("__name__".into(), Global::Value(Const::Text(b"__main__".to_vec()))));
    out.push(("__handled".into(), Global::Value(Const::Bool(false))));
    out
}

pub(super) fn methods() -> Vec<(u8, &'static str, I)> {
    let text: &[(&str, I)] = &[
        ("upper", I::TextUpper),
        ("lower", I::TextLower),
        ("strip", I::TextTrim),
        ("lstrip", I::TextTrimStart),
        ("rstrip", I::TextTrimEnd),
        ("startswith", I::TextStartsWith),
        ("endswith", I::TextEndsWith),
        ("join", I::TextJoin),
        ("replace", I::TextReplace),
        ("split", I::TextSplitMax),
        ("count", I::TextCount),
        ("find", I::TextFind),
        ("rfind", I::TextFindLast),
        ("capitalize", I::TextCapitalize),
        ("isdigit", I::TextIsDigit),
        ("isalpha", I::TextIsAlpha),
        ("isspace", I::TextIsSpace),
        ("isupper", I::TextIsUpper),
        ("islower", I::TextIsLower),
        ("center", I::TextCenter),
        ("ljust", I::TextPadEnd),
        ("rjust", I::TextPadStart),
        ("splitlines", I::TextSplitLines),
        ("partition", I::TextPartition),
        ("removeprefix", I::TextTrimPrefix),
        ("removesuffix", I::TextTrimSuffix),
        ("format", I::TextFormatBraces),
        ("encode", I::TextEncode),
    ];
    let list: &[(&str, I)] = &[
        ("append", I::ListPush),
        ("pop", I::ListPop),
        ("insert", I::ListInsert),
        ("remove", I::ListRemoveValue),
        ("reverse", I::ListReverse),
        ("copy", I::ListCopy),
        ("clear", I::ListClear),
        ("extend", I::ListExtend),
        ("count", I::ListCount),
    ];
    let map: &[(&str, I)] = &[
        ("get", I::MapGetOr),
        ("pop", I::MapPop),
        ("setdefault", I::MapSetDefault),
        ("copy", I::MapCopy),
        ("clear", I::MapClear),
    ];
    let set: &[(&str, I)] = &[
        ("add", I::SetAdd),
        ("discard", I::MapDelete),
        ("union", I::SetUnion),
        ("intersection", I::SetIntersection),
        ("difference", I::SetDifference),
        ("symmetric_difference", I::SetSymmetricDifference),
        ("issubset", I::SetIsSubset),
        ("copy", I::MapCopy),
        ("clear", I::MapClear),
    ];
    let frozen_set: &[(&str, I)] = &[
        ("union", I::SetUnion),
        ("intersection", I::SetIntersection),
        ("difference", I::SetDifference),
        ("symmetric_difference", I::SetSymmetricDifference),
        ("issubset", I::SetIsSubset),
        ("copy", I::MapCopy),
    ];
    let tuple: &[(&str, I)] = &[("count", I::ListCount)];
    let buffer: &[(&str, I)] = &[("decode", I::BytesDecode), ("find", I::BytesFind)];
    let typed: &[(&str, I)] = &[
        ("tobytes", I::TypedToBytes),
        ("tolist", I::TypedToList),
        ("cast", I::TypedCast),
        ("release", I::TypedRelease),
        ("append", I::TypedAppend),
        ("extend", I::TypedExtend),
        ("pop", I::TypedPop),
        ("insert", I::TypedInsert),
        ("frombytes", I::TypedFromBytes),
        ("count", I::ListCount),
        ("reverse", I::ListReverse),
    ];
    let mut out = Vec::new();
    for (kind, table) in [(abi::ON_TEXT, text), (abi::ON_LIST, list), (abi::ON_MAP, map), (abi::ON_SET, set), (abi::ON_FROZEN_SET, frozen_set), (abi::ON_TUPLE, tuple), (abi::ON_BUFFER, buffer), (abi::ON_TYPED, typed)] {
        out.extend(table.iter().map(|&(name, id)| (kind, name, id)));
    }
    out
}

pub(super) fn properties() -> Vec<(u8, &'static str, I)> {
    vec![
        (abi::ON_TYPED, "nbytes", I::TypedByteLength),
        (abi::ON_TYPED, "itemsize", I::TypedElementSize),
        (abi::ON_TYPED, "format", I::TypedFormat),
        (abi::ON_TYPED, "typecode", I::TypedFormat),
        (abi::ON_TYPED, "readonly", I::TypedReadOnly),
        (abi::ON_TYPED, "obj", I::TypedBuffer),
    ]
}

pub(super) fn hooks() -> Vec<(Hook, &'static str)> {
    vec![
        (Hook::Add, "__add__"),
        (Hook::Sub, "__sub__"),
        (Hook::Mul, "__mul__"),
        (Hook::Div, "__truediv__"),
        (Hook::IDiv, "__floordiv__"),
        (Hook::Mod, "__mod__"),
        (Hook::Pow, "__pow__"),
        (Hook::And, "__and__"),
        (Hook::Or, "__or__"),
        (Hook::Xor, "__xor__"),
        (Hook::Shl, "__lshift__"),
        (Hook::Shr, "__rshift__"),
        (Hook::ReflectedAdd, "__radd__"),
        (Hook::ReflectedSub, "__rsub__"),
        (Hook::ReflectedMul, "__rmul__"),
        (Hook::ReflectedDiv, "__rtruediv__"),
        (Hook::Neg, "__neg__"),
        (Hook::Invert, "__invert__"),
        (Hook::Eq, "__eq__"),
        (Hook::Lt, "__lt__"),
        (Hook::Le, "__le__"),
        (Hook::Gt, "__gt__"),
        (Hook::Ge, "__ge__"),
        (Hook::Len, "__len__"),
        (Hook::GetIndex, "__getitem__"),
        (Hook::SetIndex, "__setitem__"),
        (Hook::DeleteIndex, "__delitem__"),
        (Hook::GetMissing, "__getattr__"),
        (Hook::Call, "__call__"),
        (Hook::Construct, "__new__"),
        (Hook::Initialize, "__init__"),
        (Hook::Iterate, "__iter__"),
        (Hook::Next, "__next__"),
        (Hook::Contains, "__contains__"),
        (Hook::ToText, "__str__"),
        (Hook::ToRepresentation, "__repr__"),
        (Hook::Truth, "__bool__"),
        (Hook::FieldRead, "__getattribute__"),
        (Hook::FieldWrite, "__setattr__"),
        (Hook::FieldErase, "__delattr__"),
        (Hook::MemberRead, "__get__"),
        (Hook::MemberWrite, "__set__"),
        (Hook::MemberErase, "__delete__"),
        (Hook::Hash, "__hash__"),
        (Hook::KeyEq, "__eq__"),
        (Hook::ToFloat, "__float__"),
        (Hook::ToInteger, "__int__"),
        (Hook::ToIndex, "__index__"),
        (Hook::ArithOther, "__arith_other"),
        (Hook::SliceKey, "__slice_key"),
        (Hook::InplaceOp, "__inplace_op"),
        (Hook::Absent, "__fallback"),
        (Hook::Format, "__format__"),
        (Hook::Abs, "__abs__"),
        (Hook::Await, "__await__"),
    ]
}

pub(super) fn kind_names() -> Vec<(u8, &'static str)> {
    vec![
        (abi::ON_TEXT, "str"),
        (abi::ON_LIST, "list"),
        (abi::ON_MAP, "dict"),
        (abi::ON_SET, "set"),
        (abi::ON_FROZEN_SET, "frozenset"),
        (abi::ON_FUNCTION, "function"),
        (abi::ON_NUMBER, "float"),
        (abi::ON_ITERATOR, "generator"),
        (abi::ON_TUPLE, "tuple"),
        (abi::ON_OBJECT, "object"),
        (abi::NAME_CLASS, "class"),
        (abi::ON_BOOL, "bool"),
        (abi::ON_NIL, "None"),
        (abi::NAME_NIL_TYPE, "NoneType"),
        (abi::NAME_NATIVE, "builtin_function_or_method"),
        (abi::ON_INTEGER, "int"),
        (abi::ON_BIGINT, "int"),
        (abi::ON_TRUE, "True"),
        (abi::ON_BUFFER, "bytes"),
        (abi::ON_TYPED, "memoryview"),
        (abi::ON_FALSE, "False"),
        (abi::ON_FIBER, "generator"),
        (abi::NAME_PROTOTYPE, "__class__"),
        (abi::NAME_BOXED, "\0v"),
    ]
}

pub(super) fn errors() -> Vec<(u32, &'static str)> {
    vec![
        (abi::OVERFLOW, "OverflowError"),
        (BOUNDS, "IndexError"),
        (MISSING, "KeyError"),
        (abi::MISSING_KEY, "KeyError"),
        (abi::MISSING_FIELD, "AttributeError"),
        (abi::MISSING_NAME, "NameError"),
        (abi::UNSET_NAME, "UnboundLocalError"),
        (TYPE, "TypeError"),
        (abi::ARITY, "TypeError"),
        (abi::NOT_CALLABLE, "TypeError"),
        (abi::NOT_ITERABLE, "TypeError"),
        (ENCODING, "ValueError"),
        (abi::DOMAIN, "ValueError"),
        (abi::UNPACK_COUNT, "ValueError"),
        (abi::MALFORMED, "ValueError"),
        (abi::ZERO_DIVISION, "ZeroDivisionError"),
        (ALLOCATION, "MemoryError"),
        (abi::STACK_LIMIT, "RecursionError"),
        (abi::STOPPED, "StopIteration"),
        (abi::CHANGED, "RuntimeError"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_follow_their_bases() {
        for (i, &(name, base)) in CLASSES.iter().enumerate() {
            if let Some(base) = base {
                assert!(CLASSES[..i].iter().any(|c| c.0 == base), "{name} precedes {base}");
            }
        }
    }

    #[test]
    fn error_classes_exist() {
        for (_, name) in errors() {
            assert!(CLASSES.iter().any(|c| c.0 == name), "{name}");
        }
    }

    #[test]
    fn names_are_unique() {
        let all = globals();
        for (i, (name, _)) in all.iter().enumerate() {
            assert!(all[..i].iter().all(|(other, _)| other != name), "{name}");
        }
        let methods = methods();
        for (i, m) in methods.iter().enumerate() {
            assert!(methods[..i].iter().all(|o| (o.0, o.1) != (m.0, m.1)), "{}", m.1);
        }
    }
}

/// CPython's wording of the errors the runtime raises.
pub(super) fn messages() -> Vec<(u32, &'static str)> {
    vec![
        (abi::MSG_CALL, "'{0}' object is not callable"),
        (abi::MSG_ARITH, "unsupported operand type(s) for {3}: '{1}' and '{2}'"),
        (abi::MSG_COMPARE, "'{2}' not supported between instances of '{0}' and '{1}'"),
        (abi::MSG_COMPARE_SAME, "'{1}' not supported between instances of '{0}' and '{0}'"),
        (abi::MSG_POSITION, "{0} index out of range"),
        (abi::MSG_CHANGED_KEYED, "dictionary changed size during iteration"),
        (abi::MSG_CHANGED_UNIQUE, "Set changed size during iteration"),
        (abi::MSG_NUMBER_REQUIRED, "must be real number, not {0}"),
        (abi::MSG_DELETE, "'{0}' object doesn't support item deletion"),
        (abi::MSG_DELETE_POSITION, "{0} assignment index out of range"),
        (abi::MSG_NOT_NUMBER, "could not convert string to float: {0}"),
        (abi::MSG_NOT_INTEGER, "invalid literal for int() with base {1}: {0}"),
        (abi::MSG_UNPACK_SHORT, "not enough values to unpack (expected {0}, got {1})"),
        (abi::MSG_UNPACK_LONG, "too many values to unpack (expected {0}{1})"),
        (abi::MSG_INDEX, "'{0}' object is not subscriptable"),
        (abi::MSG_STORE, "'{0}' object does not support item assignment"),
        (abi::MSG_LENGTH, "object of type '{0}' has no len()"),
        (abi::MSG_NEGATE, "bad operand type for unary -: '{0}'"),
        (abi::MSG_NAME, "name '{0}' is not defined"),
        (abi::MSG_UNSET, "cannot access local variable '{0}' where it is not associated with a value"),
        (abi::MSG_FIELD, "'{0}' object has no attribute '{1}'"),
        (abi::MSG_CLASS_FIELD, "type object '{0}' has no attribute '{1}'"),
        (abi::MSG_UNHASHABLE, "unhashable type: '{0}'"),
        (abi::MSG_NOT_AWAITABLE, "'{0}' object can't be awaited"),
        (abi::MSG_CONCAT_TEXT, "can only concatenate str (not \"{0}\") to str"),
        (abi::MSG_KEY, "{0}"),
        (abi::MSG_CONCAT, "can only concatenate {0} (not \"{1}\") to {0}"),
        (abi::MSG_ARGUMENT, "argument {0} must be {1}, not {2}"),
        (abi::MSG_DETAIL, "{0}"),
        (abi::MSG_MISSING, "{2}() missing required argument (pos {0})"),
        (abi::MSG_CALL_METHOD, "'{0}' object is not callable"),
        (abi::MSG_ARGS_MISSING_ONE, "{0}() missing 1 required positional argument: {1}"),
        (abi::MSG_ARGS_MISSING_TWO, "{0}() missing 2 required positional arguments: {1} and {2}"),
        (abi::MSG_ARGS_MISSING_MANY, "{0}() missing {1} required positional arguments: {2}, and {3}"),
        (abi::MSG_NAMED_MISSING_ONE, "{0}() missing 1 required keyword-only argument: {1}"),
        (abi::MSG_NAMED_MISSING_TWO, "{0}() missing 2 required keyword-only arguments: {1} and {2}"),
        (abi::MSG_NAMED_MISSING_MANY, "{0}() missing {1} required keyword-only arguments: {2}, and {3}"),
        (abi::MSG_ARGS_TOO_MANY, "{0}() takes {1} positional arguments but {2} were given"),
        (abi::MSG_ARGS_TOO_MANY_ONE, "{0}() takes 1 positional argument but {1} were given"),
        (abi::MSG_ARGS_TOO_MANY_ONE_GIVEN, "{0}() takes {1} positional arguments but 1 was given"),
        (abi::MSG_ARGS_TOO_MANY_RANGE, "{0}() takes from {1} to {2} positional arguments but {3} were given"),
        (abi::MSG_NAME_UNKNOWN, "{0}() got an unexpected keyword argument {1}"),
        (abi::MSG_NAME_REPEATED, "{0}() got multiple values for argument {1}"),
    ]
}
