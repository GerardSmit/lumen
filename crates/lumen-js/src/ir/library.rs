//! The JavaScript library as the dynamic tier sees it: which intrinsic each global, method and
//! property denotes.

#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic::{
    self as abi, Hook, Intrinsic as I, ON_BOOL, ON_FIBER, ON_FUNCTION, ON_ITERATOR, ON_LIST, ON_MAP, ON_NIL, ON_NULL, ON_NUMBER, ON_OBJECT,
    ON_BIGINT, ON_BUFFER, ON_PROMISE, ON_REGEX, ON_SET, ON_SYMBOL, ON_TEXT, ON_TYPED,
};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{Const, Global};
use lumen_vm::kind::Kinds;

#[cfg(feature = "aot-dynamic")]
fn native(name: &str, id: I) -> (String, Global) {
    (name.to_string(), Global::Value(Const::Native(id)))
}

#[cfg(feature = "aot-dynamic")]
fn number(name: &str, n: f64) -> (String, Global) {
    (name.to_string(), Global::Value(Const::Num(n)))
}

#[cfg(feature = "aot-dynamic")]
fn library(name: &str, members: Vec<(String, Global)>) -> (String, Global) {
    (name.to_string(), Global::Library(members))
}

#[cfg(feature = "aot-dynamic")]
/// A namespace of functions that is also called, and constructed when `construct` is set.
fn callable(name: &str, call: I, construct: Option<I>, mut fields: Vec<(String, Global)>) -> (String, Global) {
    fields.push(("name".to_string(), Global::Value(Const::text(name))));
    (name.to_string(), Global::Callable { call, construct, fields })
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn globals() -> Vec<(String, Global)> {
    use std::f64::consts as c;
    // Unbound operations for the generic prototype adapters. An own property of
    // the receiver must not change what e.g. Array.prototype.slice.call does.
    let operations = |kind| methods().into_iter()
        .filter(|(on, _, _)| *on == kind)
        .map(|(_, name, id)| native(name, id)).collect();
    let math = vec![
        native("floor", I::Floor), native("ceil", I::Ceil), native("round", I::Round),
        native("trunc", I::Truncate), native("sqrt", I::Sqrt), native("abs", I::Abs),
        native("min", I::Min), native("max", I::Max), native("sin", I::Sin), native("cos", I::Cos),
        native("tan", I::Tan), native("asin", I::Asin), native("acos", I::Acos), native("atan", I::Atan),
        native("atan2", I::Atan2), native("exp", I::Exp), native("log", I::Log), native("log2", I::Log2),
        native("log10", I::Log10), native("pow", I::Pow), native("hypot", I::Hypot), native("sign", I::Sign),
        native("cbrt", I::Cbrt), native("sinh", I::Sinh), native("cosh", I::Cosh), native("tanh", I::Tanh),
        native("random", I::RandomNext), native("fround", I::ToFloat32), native("clz32", I::BitCountLeadingZeros32),
        native("imul", I::MultiplyInt32), native("expm1", I::Expm1), native("log1p", I::Log1p),
        native("asinh", I::Asinh), native("acosh", I::Acosh), native("atanh", I::Atanh),
        number("PI", c::PI), number("E", c::E), number("LN2", c::LN_2), number("LN10", c::LN_10),
        number("LOG2E", c::LOG2_E), number("LOG10E", c::LOG10_E), number("SQRT2", c::SQRT_2),
        number("SQRT1_2", c::FRAC_1_SQRT_2),
    ];
    let console = vec![
        native("log", I::Print), native("info", I::Print), native("debug", I::Print),
        native("error", I::PrintError), native("warn", I::PrintError),
    ];
    let number_ns = vec![
        native("isNaN", I::IsNan), native("isFinite", I::IsFinite), native("isInteger", I::IsInteger),
        native("isSafeInteger", I::IsSafeInteger), native("parseFloat", I::ParseNumber),
        native("parseInt", I::ParseInteger),
        number("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0), number("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        number("EPSILON", f64::EPSILON), number("MAX_VALUE", f64::MAX), number("MIN_VALUE", 5e-324),
        number("POSITIVE_INFINITY", f64::INFINITY), number("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        number("NaN", f64::NAN),
    ];
    let object_ns = vec![
        native("keys", I::ObjectKeys), native("values", I::ObjectValues), native("entries", I::ObjectEntries),
        native("assign", I::ObjectAssign), native("create", I::ObjectCreate), native("freeze", I::Freeze),
        native("isFrozen", I::IsFrozen), native("getPrototypeOf", I::GetMetatable),
        native("setPrototypeOf", I::SetMetatable), native("hasOwn", I::HasOwn),
        native("getOwnPropertyNames", I::OwnKeys), native("getOwnPropertySymbols", I::SymbolKeys),
        native("getOwnPropertyDescriptor", I::Unavailable), native("getOwnPropertyDescriptors", I::Unavailable),
        native("defineProperties", I::Unavailable), native("seal", I::Unavailable),
        native("isSealed", I::Unavailable), native("preventExtensions", I::Unavailable),
        native("isExtensible", I::Unavailable), native("groupBy", I::Unavailable),
    ];
    let reflect = vec![
        native("ownKeys", I::ObjectKeys), native("has", I::HasAttribute), native("get", I::GetAttribute),
        native("set", I::TrySetAttribute), native("getPrototypeOf", I::GetMetatable),
        native("setPrototypeOf", I::SetMetatable), native("apply", I::ApplyWithReceiver),
        native("construct", I::ConstructList), native("deleteProperty", I::DeleteAttribute),
        native("defineProperty", I::Unavailable), native("getOwnPropertyDescriptor", I::Unavailable),
        native("isExtensible", I::Unavailable), native("preventExtensions", I::Unavailable),
    ];
    let array_ns = vec![native("from", I::ListFrom), native("isArray", I::IsList), native("of", I::ListOf)];
    let promise_ns = vec![
        native("resolve", I::PromiseResolve), native("reject", I::PromiseReject), native("all", I::PromiseAll),
        native("withResolvers", I::Unavailable), native("race", I::PromiseRace), native("allSettled", I::PromiseAllSettled), native("any", I::PromiseAny),
    ];
    let mut out = vec![
        library("console", console),
        library("Reflect", reflect),
        native("Proxy", I::Unavailable), native("%eval", I::Unavailable), native("%import", I::Unavailable), native("structuredClone", I::Unavailable),
        native("encodeURIComponent", I::UriEncode), native("decodeURIComponent", I::UriDecode),
        native("encodeURI", I::Unavailable), native("decodeURI", I::Unavailable),
        library("__host", vec![
            library("listMethods", operations(ON_LIST)), library("textMethods", operations(ON_TEXT)),
            native("epoch", I::ClockEpoch), native("monotonic", I::ClockMonotonic),
            native("timeField", I::TimeField), native("timeWith", I::TimeWith), native("timeParse", I::TimeParse), native("timeText", I::TimeText), native("toPrimitive", I::ToPrimitive), native("label", I::KindLabel), native("globals", I::Globals),
            native("defineProperty", I::DefineProperty), native("flags", I::ObjectFlags), native("entry", I::OwnEntry), native("jsonParse", I::JsonParse), native("jsonStringify", I::JsonStringify), native("keys", I::ObjectKeys), native("values", I::ObjectValues), native("entries", I::ObjectEntries),
            native("steps", I::ListValues), native("stepPairs", I::MapEntries), native("step", I::IteratorNext), native("watch", I::WatchMember),
            native("getProto", I::GetMetatable), native("setProto", I::SetMetatable), native("toObject", I::ToObject), native("rget", I::GetAttribute), native("rset", I::TrySetAttribute),
            native("functionSource", I::FunctionSource), native("radix", I::NumberToRadix), native("addOwn", I::AddOwn),
            native("bind", I::BindReceiver), native("padStart", I::TextPadStart), native("exec", I::PatternExec),
            native("lower", I::TextLower), native("unit", I::TextUnitAt), native("listSlice", I::ListSlice), native("textSlice", I::TextSlice),
            native("then", I::PromiseThen), native("mapGet", I::MapGet), native("mapSet", I::MapSet), native("setAdd", I::SetAdd),
            native("listMap", I::ListMap), native("eachEntry", I::MapForEach), native("typedFill", I::TypedFill), native("subarray", I::TypedSubarray), native("typedSet", I::TypedSet),
            native("rhas", I::HasAttribute), native("rapply", I::ApplyWithReceiver), native("rconstruct", I::ConstructList), native("rdelete", I::DeleteAttribute), native("timer", I::PromiseTimer), native("uriEncode", I::UriEncode), native("uriDecode", I::UriDecode), native("bufNew", I::BufferNew),
            native("bufFromText", I::BufferFromText), native("bufToText", I::BufferToText), native("bufLength", I::BufferLength),
            native("readU8", I::BufferReadU8), native("writeU8", I::BufferWriteU8), native("readF32", I::BufferReadF32),
            native("readF64", I::BufferReadF64), native("writeF32", I::BufferWriteF32), native("writeF64", I::BufferWriteF64),
            native("typedNew", I::TypedNew), native("typedConstructs", I::TypedConstructs), native("typedFrom", I::TypedFrom), native("typedBuffer", I::TypedBuffer),
            native("typedOffset", I::TypedByteOffset), native("typedByteLength", I::TypedByteLength), native("typedGet", I::TypedGet),
            native("typedPut", I::TypedPut), native("typedCompare", I::TypedCompare), native("bufResize", I::BufferResize),
            native("bufTransfer", I::BufferTransfer), native("bufEncode", I::BufferEncode), native("bufDecode", I::BufferDecode)]),
        library("Math", math),
        callable("Number", I::NumberOf, None, number_ns),
        callable("String", I::ToText, None, vec![
            native("fromCharCode", I::TextFromUnits), native("fromCodePoint", I::TextFromCodePoints),
            native("raw", I::Unavailable),
        ]),
        callable("Boolean", I::ToBool, None, vec![]),
        callable("Function", I::Unavailable, None, vec![]),
        callable("Object", I::ObjectOf, Some(I::ObjectOf), object_ns),
        callable("Array", I::ListConstruct, Some(I::ListConstruct), array_ns),
        callable("Promise", I::OnlyConstructs, Some(I::PromiseNew), promise_ns),
        callable("Symbol", I::UniqueKey, None, [native("%symbol", I::ToSymbol)].into_iter().chain(["iterator", "asyncIterator", "dispose", "asyncDispose", "hasInstance", "metadata", "toPrimitive", "toStringTag", "match", "matchAll", "replace", "search", "split"]
            .iter()
            .map(|n| (n.to_string(), Global::Value(super::symbol(n))))
            .collect::<Vec<_>>()).collect()),
        callable("Map", I::OnlyConstructs, Some(I::MapFrom), vec![]),
        callable("Set", I::OnlyConstructs, Some(I::SetFrom), vec![]),
        callable("BigInt", I::ToBig, None, vec![native("asIntN", I::BigAsIntN), native("asUintN", I::BigAsUintN)]),
        native("parseInt", I::ParseInteger), native("parseFloat", I::ParseNumber),
        native("isNaN", I::IsNan), native("isFinite", I::IsFinite),
        ("NaN".to_string(), Global::Value(Const::Num(f64::NAN))),
        ("Infinity".to_string(), Global::Value(Const::Num(f64::INFINITY))),
        ("undefined".to_string(), Global::Value(Const::Nil)),
        ("Error".to_string(), Global::ErrorClass { base: None }),
        library("JSON", vec![native("parse", I::JsonParse), native("stringify", I::JsonStringify)]),
        native("RegExp", I::RegexCompile),
    ];
    for name in ["TypeError", "RangeError", "ReferenceError", "SyntaxError", "EvalError", "URIError"] {
        out.push((name.to_string(), Global::ErrorClass { base: Some("Error".to_string()) }));
    }
    out
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn methods() -> Vec<(u8, &'static str, I)> {
    vec![
        (ON_TEXT, "charAt", I::TextCharAt), (ON_TEXT, "at", I::TextAt), (ON_TEXT, "charCodeAt", I::TextUnitAt),
        (ON_TEXT, "codePointAt", I::TextCodePointAt), (ON_TEXT, "indexOf", I::TextFind),
        (ON_TEXT, "lastIndexOf", I::TextFindLast), (ON_TEXT, "includes", I::TextContains),
        (ON_TEXT, "startsWith", I::TextStartsWith), (ON_TEXT, "endsWith", I::TextEndsWith),
        (ON_TEXT, "split", I::PatternSplit), (ON_TEXT, "trim", I::TextTrim), (ON_TEXT, "trimStart", I::TextTrimStart),
        (ON_TEXT, "trimEnd", I::TextTrimEnd), (ON_TEXT, "toUpperCase", I::TextUpper),
        (ON_TEXT, "toLowerCase", I::TextLower), (ON_TEXT, "repeat", I::TextRepeat),
        (ON_TEXT, "padStart", I::TextPadStart), (ON_TEXT, "padEnd", I::TextPadEnd), (ON_TEXT, "slice", I::TextSlice),
        (ON_TEXT, "substring", I::TextBetween), (ON_TEXT, "substr", I::TextSubstringBack),
        (ON_TEXT, "normalize", I::TextNormalizeForm), (ON_TEXT, "isWellFormed", I::TextIsWellFormed), (ON_TEXT, "toWellFormed", I::TextToWellFormed), (ON_TEXT, "toLocaleString", I::ToText), (ON_TEXT, "replace", I::PatternReplace),
        (ON_TEXT, "replaceAll", I::PatternReplaceAll), (ON_TEXT, "match", I::PatternMatch),
        (ON_TEXT, "matchAll", I::PatternMatchAll), (ON_TEXT, "search", I::PatternSearch),
        (ON_TEXT, "localeCompare", I::TextCollate), (ON_TEXT, "toString", I::ToText),
        (ON_TEXT, "valueOf", I::ToText), (ON_TEXT, "concat", I::TextConcat), (ON_TEXT, "trimLeft", I::TextTrimStart),
        (ON_TEXT, "trimRight", I::TextTrimEnd), (ON_TEXT, "toLocaleUpperCase", I::TextUpper),
        (ON_TEXT, "toLocaleLowerCase", I::TextLower),
        (ON_REGEX, "test", I::PatternTest), (ON_REGEX, "exec", I::PatternExec),
        (ON_LIST, "push", I::ListPush), (ON_LIST, "pop", I::ListPop), (ON_LIST, "shift", I::ListShift),
        (ON_LIST, "unshift", I::ListUnshift), (ON_LIST, "slice", I::ListSlice), (ON_LIST, "splice", I::ListSplice),
        (ON_LIST, "concat", I::ListConcat), (ON_LIST, "indexOf", I::ListIndexOf),
        (ON_LIST, "lastIndexOf", I::ListLastIndexOf), (ON_LIST, "includes", I::ListContains),
        (ON_LIST, "reverse", I::ListReverse), (ON_LIST, "sort", I::ListSort), (ON_LIST, "map", I::ListMap),
        (ON_LIST, "filter", I::ListFilter), (ON_LIST, "reduce", I::ListReduce),
        (ON_LIST, "reduceRight", I::ListReduceRight), (ON_LIST, "forEach", I::ListForEach),
        (ON_LIST, "find", I::ListFind), (ON_LIST, "findIndex", I::ListFindIndex), (ON_LIST, "some", I::ListSome),
        (ON_LIST, "every", I::ListEvery), (ON_LIST, "flat", I::ListFlat), (ON_LIST, "flatMap", I::ListFlatMap),
        (ON_LIST, "fill", I::ListFill), (ON_LIST, "join", I::TextJoin),
        (ON_LIST, "at", I::ListAt), (ON_LIST, "findLast", I::ListFindLast),
        (ON_LIST, "findLastIndex", I::ListFindLastIndex),
        (ON_LIST, "toString", I::TextJoin), (ON_LIST, "toReversed", I::ListReversed),
        (ON_LIST, "toSorted", I::ListSorted), (ON_LIST, "copyWithin", I::ListCopyWithin),
        (ON_LIST, "with", I::ListWith), (ON_LIST, "toSpliced", I::ListToSpliced),
        (ON_LIST, "keys", I::ListKeys), (ON_LIST, "values", I::ListValues), (ON_LIST, "entries", I::ListEntries),
        (ON_TYPED, "slice", I::TypedSlice), (ON_TYPED, "subarray", I::TypedSubarray), (ON_TYPED, "fill", I::TypedFill),
        (ON_TYPED, "set", I::TypedSet), (ON_TYPED, "copyWithin", I::TypedCopyWithin), (ON_TYPED, "forEach", I::ListForEach), (ON_TYPED, "map", I::ListMap),
        (ON_TYPED, "filter", I::ListFilter), (ON_TYPED, "reduce", I::ListReduce), (ON_TYPED, "reduceRight", I::ListReduceRight),
        (ON_TYPED, "find", I::ListFind), (ON_TYPED, "findIndex", I::ListFindIndex), (ON_TYPED, "findLast", I::ListFindLast),
        (ON_TYPED, "findLastIndex", I::ListFindLastIndex), (ON_TYPED, "some", I::ListSome), (ON_TYPED, "every", I::ListEvery),
        (ON_TYPED, "indexOf", I::ListIndexOf), (ON_TYPED, "lastIndexOf", I::ListLastIndexOf), (ON_TYPED, "includes", I::ListContains),
        (ON_TYPED, "join", I::TextJoin), (ON_TYPED, "toString", I::TextJoin), (ON_TYPED, "at", I::ListAt),
        (ON_TYPED, "keys", I::ListKeys), (ON_TYPED, "entries", I::ListEntries), (ON_TYPED, "values", I::Iterator),
        (ON_TYPED, "reverse", I::ListReverse), (ON_TYPED, "sort", I::ListSort), (ON_TYPED, "toReversed", I::ListReversed),
        (ON_TYPED, "toSorted", I::ListSorted), (ON_TYPED, "with", I::ListWith), (ON_BUFFER, "slice", I::TypedBufferSlice), (ON_BUFFER, "resize", I::BufferResize),
        (ON_BUFFER, "transfer", I::BufferTransfer), (ON_BUFFER, "transferToFixedLength", I::BufferTransfer),
        (ON_SET, "union", I::SetUnion), (ON_SET, "intersection", I::SetIntersection),
        (ON_SET, "difference", I::SetDifference), (ON_SET, "symmetricDifference", I::SetSymmetricDifference),
        (ON_SET, "isSubsetOf", I::SetIsSubset), (ON_SET, "isSupersetOf", I::SetIsSuperset), (ON_SET, "isDisjointFrom", I::SetIsDisjoint),
        (ON_FIBER, "next", I::IteratorNext), (ON_FIBER, "return", I::IteratorReturn),
        (ON_FIBER, "throw", I::IteratorThrow), (ON_ITERATOR, "next", I::IteratorNext),
        (ON_NUMBER, "toLocaleString", I::ToText), (ON_BOOL, "valueOf", I::ToBool),
        (ON_NUMBER, "toPrecision", I::NumberToPrecision), (ON_NUMBER, "toExponential", I::NumberToExponential),
        (ON_NUMBER, "valueOf", I::NumberOf),
        (ON_MAP, "get", I::MapGet), (ON_MAP, "set", I::MapSet), (ON_MAP, "has", I::MapHas),
        (ON_MAP, "delete", I::MapDelete), (ON_MAP, "clear", I::MapClear), (ON_MAP, "keys", I::MapKeys),
        (ON_MAP, "values", I::MapValues), (ON_MAP, "entries", I::MapEntries), (ON_MAP, "forEach", I::MapForEach),
        (ON_SET, "add", I::SetAdd), (ON_SET, "has", I::MapHas), (ON_SET, "delete", I::MapDelete),
        (ON_SET, "clear", I::MapClear), (ON_SET, "values", I::MapKeys), (ON_SET, "keys", I::MapKeys),
        (ON_SET, "entries", I::MapEntries), (ON_SET, "forEach", I::MapForEach),
        (ON_BIGINT, "toString", I::NumberToRadix), (ON_BIGINT, "toLocaleString", I::ToText), (ON_BIGINT, "valueOf", I::ToBig),
        (ON_NUMBER, "toFixed", I::NumberToFixed), (ON_NUMBER, "toString", I::NumberToRadix),
        (ON_BOOL, "toString", I::ToText), (ON_REGEX, "toString", I::ToText),
        (ON_FUNCTION, "call", I::CallWithReceiver), (ON_FUNCTION, "apply", I::ApplyWithReceiver),
        (ON_FUNCTION, "bind", I::BindReceiver),
        (ON_PROMISE, "then", I::PromiseThen), (ON_PROMISE, "catch", I::PromiseCatch),
        (ON_PROMISE, "finally", I::PromiseFinally),
        (ON_OBJECT, "hasOwnProperty", I::HasOwn),
        (ON_TEXT, "Symbol.iterator", I::Iterator), (ON_LIST, "Symbol.iterator", I::Iterator),
        (ON_MAP, "Symbol.iterator", I::Iterator), (ON_SET, "Symbol.iterator", I::Iterator),
        (ON_TYPED, "Symbol.iterator", I::Iterator), (ON_FIBER, "Symbol.iterator", I::Iterator),
        (ON_ITERATOR, "Symbol.iterator", I::Iterator),
    ]
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn properties() -> Vec<(u8, &'static str, I)> {
    vec![(ON_FUNCTION, "name", I::FunctionName), (ON_FUNCTION, "length", I::FunctionRequired),
        (ON_TEXT, "length", I::Length), (ON_LIST, "length", I::Length), (ON_MAP, "size", I::MapSize),
        (ON_SET, "size", I::MapSize), (ON_TEXT, "description", I::SymbolDescription),
        (ON_TYPED, "length", I::Length), (ON_TYPED, "buffer", I::TypedBuffer), (ON_TYPED, "byteOffset", I::TypedByteOffset),
        (ON_TYPED, "byteLength", I::TypedByteLength), (ON_TYPED, "BYTES_PER_ELEMENT", I::TypedElementSize),
        (ON_BUFFER, "byteLength", I::BufferLength), (ON_BUFFER, "maxByteLength", I::BufferMaxLength),
        (ON_BUFFER, "resizable", I::BufferResizable), (ON_REGEX, "source", I::RegexSource), (ON_REGEX, "flags", I::RegexFlags), (ON_REGEX, "lastIndex", I::RegexLastIndex),
        (ON_REGEX, "global", I::RegexGlobal), (ON_REGEX, "ignoreCase", I::RegexIgnoreCase), (ON_REGEX, "multiline", I::RegexMultiline),
        (ON_REGEX, "sticky", I::RegexSticky), (ON_REGEX, "unicode", I::RegexUnicode), (ON_REGEX, "dotAll", I::RegexDotAll),
        (ON_REGEX, "hasIndices", I::RegexHasIndices)].into_iter()
        .chain([ON_TEXT, ON_MAP, ON_SET, ON_FUNCTION, ON_ITERATOR, ON_PROMISE, ON_FIBER, ON_BUFFER, ON_BIGINT, ON_TYPED].map(|on| (on, "Symbol.toStringTag", I::KindLabel)))
        .collect()
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn hooks() -> Vec<(Hook, &'static str)> {
    vec![
        (Hook::Iterate, "Symbol.iterator"), (Hook::IterateAsync, "Symbol.asyncIterator"), (Hook::Next, "next"), (Hook::Return, "return"), (Hook::Throw, "throw"), (Hook::ToText, "toString"),
        (Hook::Weak, "%weak"), (Hook::GetMissing, "%get"), (Hook::SetMissing, "%set"),
        (Hook::ToFloat, "valueOf"), (Hook::DeleteIndex, "%delete"), (Hook::Contains, "%has"), (Hook::Call, "%call"), (Hook::Construct, "%construct"), (Hook::Initialize, "\0init"),
        (Hook::HasInstance, "Symbol.hasInstance"), (Hook::ToPrimitive, "Symbol.toPrimitive"),
    ]
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn views() -> Vec<(u32, &'static str)> {
    vec![(abi::ELEM_I8, "Int8Array"), (abi::ELEM_U8, "Uint8Array"), (abi::ELEM_U8_CLAMPED, "Uint8ClampedArray"),
        (abi::ELEM_I16, "Int16Array"), (abi::ELEM_U16, "Uint16Array"), (abi::ELEM_I32, "Int32Array"), (abi::ELEM_U32, "Uint32Array"),
        (abi::ELEM_F32, "Float32Array"), (abi::ELEM_F64, "Float64Array")]
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn kind_names() -> Vec<(u8, &'static str)> {
    vec![(ON_TEXT, "string"), (ON_NUMBER, "number"), (ON_BOOL, "boolean"), (ON_FUNCTION, "function"),
        (ON_LIST, "object"), (ON_MAP, "object"), (ON_SET, "object"), (ON_OBJECT, "object"),
        (ON_PROMISE, "object"), (ON_ITERATOR, "object"), (ON_REGEX, "object"), (ON_BUFFER, "object"), (ON_TYPED, "object"), (ON_NIL, "undefined"), (ON_NULL, "null"),
        (ON_SYMBOL, "symbol"), (ON_BIGINT, "bigint")].into_iter()
        .chain([(ON_TEXT, "String"), (ON_NUMBER, "Number"), (ON_BOOL, "Boolean"), (ON_FUNCTION, "Function"), (ON_LIST, "Array"), (ON_MAP, "Map"),
            (ON_SET, "Set"), (ON_PROMISE, "Promise"), (ON_REGEX, "RegExp"), (ON_BUFFER, "ArrayBuffer"), (ON_NIL, "Undefined"), (ON_NULL, "Null"),
            (ON_SYMBOL, "Symbol"), (ON_BIGINT, "BigInt"), (ON_FIBER, "Generator")].map(|(kind, name)| (abi::NAME_LABEL + kind, name)))
        .chain([(ON_TEXT, "String Iterator"), (ON_LIST, "Array Iterator"), (ON_TYPED, "Array Iterator"), (ON_MAP, "Map Iterator"), (ON_SET, "Set Iterator"),
            (ON_REGEX, "RegExp String Iterator"), (ON_FIBER, "AsyncGenerator")].map(|(kind, name)| (abi::NAME_STEPS + kind, name)))
        .chain(views().into_iter().map(|(elements, name)| (abi::NAME_VIEW + elements as u8, name)))
        .chain([(abi::GENERATOR_BODY, "GeneratorFunction"), (abi::ASYNC_BODY, "AsyncFunction"), (abi::GENERATOR_BODY | abi::ASYNC_BODY, "AsyncGeneratorFunction")]
            .map(|(body, name)| (abi::NAME_BODY + body as u8, name)))
        // As names of the program, objects have them in shapes.
        .chain([(abi::NAME_VALUE, "value"), (abi::NAME_DONE, "done"), (abi::NAME_THEN, "then")])
        .collect()
}

/// The kinds of the values that `typeof` gives this text for.
pub(super) fn kinds_named(text: &str) -> Kinds {
    use lumen_vm::kind::*;
    match text {
        "string" => Kinds::of(&[ON_TEXT]),
        "number" => Kinds::of(&[ON_NUMBER, ON_INTEGER]),
        "boolean" => Kinds::of(&[ON_BOOL]),
        "undefined" => Kinds::of(&[ON_NIL]),
        "symbol" => Kinds::of(&[ON_SYMBOL]),
        "bigint" => Kinds::of(&[ON_BIGINT]),
        "function" => Kinds::of(&[ON_FUNCTION]),
        "object" => Kinds::of(&[ON_TEXT, ON_NUMBER, ON_INTEGER, ON_BOOL, ON_NIL, ON_SYMBOL, ON_BIGINT, ON_FUNCTION]).others(),
        _ => Kinds::default(),
    }
}

/// Those of objects and functions, and of null.
pub(super) fn any_object() -> Kinds {
    use lumen_vm::kind::*;
    Kinds::of(&[ON_TEXT, ON_NUMBER, ON_INTEGER, ON_BOOL, ON_NIL, ON_SYMBOL, ON_BIGINT]).others()
}

#[cfg(feature = "aot-dynamic")]
pub(super) fn messages() -> Vec<(u32, &'static str)> {
    vec![
        (abi::MSG_CALL, "{1} is not a function"),
        (abi::MSG_NAME, "{0} is not defined"),
        (abi::MSG_INDEX, "Cannot read properties of {0} (reading '{1}')"),
        (abi::MSG_STORE, "Cannot set properties of {0} (setting '{1}')"),
        (abi::MSG_DETAIL, "{0}"),
        (abi::MSG_ARGUMENT, "Expected {1} instead of {2}"),
        (abi::MSG_MISSING, "Expected {1} instead of undefined"),
        (abi::MSG_NUMBER_REQUIRED, "Cannot convert {0} to a number"),
        (abi::MSG_LENGTH, "Cannot read properties of {0} (reading 'length')"),
        (abi::MSG_ITERATE, "{0} is not iterable"),
        (abi::MSG_STEP, "Iterator result {0} is not an object"),
        (abi::MSG_CONSTRUCT, "{0} is not a constructor"),
        (abi::MSG_PRESENCE, "Cannot use 'in' operator to search for '{0}' in {1}"),
        (abi::MSG_NO_OBJECT, "Cannot convert undefined or null to object"),
        (abi::MSG_OVERSIZE, "Invalid {0}"),
        (abi::MSG_ENTRY, "Iterator value {0} is not an entry object"),
        (abi::MSG_ARGUMENT_LIST, "CreateListFromArrayLike called on non-object"),
        (abi::MSG_CLASS_VALUE, "Right-hand side of 'instanceof' is not an object"),
        (abi::MSG_CLASS_OBJECT, "Right-hand side of 'instanceof' is not callable"),
        (abi::MSG_CLASS_PROTOTYPE, "Function has non-object prototype '{0}' in instanceof check"),
        (abi::MSG_ZERO_DIVISION, "Division by zero"),
        (abi::MSG_ONLY_CONSTRUCTS, "Constructor requires 'new'"),
        (abi::MSG_PROTOTYPE, "Object prototype may only be an Object or null: {0}"),
        (abi::MSG_BIG_OPERAND, "Cannot convert a BigInt value to a number"),
        (abi::MSG_NOT_BIG, "Cannot convert {0} to a BigInt"),
        (abi::MSG_BIG_FRACTION, "The number {0} cannot be converted to a BigInt because it is not an integer"),
        (abi::MSG_NO_PRIMITIVE, "Cannot convert object to primitive value"),
        (abi::MSG_PRIMITIVE_ROLE, "{0} {1} is not a function"),
        (abi::MSG_SYMBOL_OPERAND, "Cannot convert a Symbol value to a {0}"),
        (abi::MSG_INEXACT_INTEGER, "result {0} exceeds Number.MAX_SAFE_INTEGER (return a BigInt)"),
    ]
}

/// The helpers the frontend calls by name, with the trigger of the [`PRELUDE`] part that defines
/// each.
pub(super) const HELPERS: &[(&str, &str)] = &[
    ("%decorate", "@"), ("%transform", "@"), ("%metadata", "@"), ("%runInitializers", "@"), ("%defineMetadata", "@"),
    ("%setParent", "super"),
];

/// The [`PRELUDE`] part with this trigger.
pub(super) fn part(trigger: &str) -> Option<&'static str> {
    PRELUDE.iter().find(|(t, _)| *t == trigger).map(|(_, code)| *code)
}

#[cfg(all(test, feature = "aot-dynamic"))]
#[test]
fn no_part_of_the_prelude_stores_under_a_computed_global_name() {
    // Such a store could change any global, so the compiler would know none of them.
    for (trigger, code) in PRELUDE {
        for table in ["__host.globals()[", " g["] {
            for (at, _) in code.match_indices(table) {
                let key = &code[at + table.len()..];
                assert!(key.starts_with(['\'', '"']), "{trigger}: {}", key.lines().next().unwrap_or_default());
            }
        }
    }
}

#[cfg(all(test, feature = "aot-dynamic"))]
#[test]
fn library_parts_leave_the_globals_known() {
    use lumen_vm::ir::{infer::{self, Found}, Intrinsic};
    for part in [
        "Object.prototype.hasOwnProperty.call({ a: 1 }, 'a')", "Array.prototype.slice.call([1, 2], 1)", "'a@b'", "new Date(5)",
        "f.bind(null, 3)", "f.apply(null, [4])", "new TypeError('x')", "new Float32Array(4)",
    ] {
        let source = format!("function f(x) {{ return Math.floor(x); }}\nconsole.log(f(1.5), {part});\n");
        let mut m = super::build(&[("input.js".into(), source)], false, &|_| false).unwrap();
        m.prepare().unwrap();
        let f = m.functions.iter().position(|f| f.name == "f").unwrap();
        let types = infer::module(&m);
        let known = types[f].library().iter().any(|(_, found)| *found == Found::Runs(Intrinsic::Floor));
        assert!(known, "{part} makes the compiler lose sight of the globals");
    }
}

const VIEWS: &str = "Uint8Array|Int8Array|Uint8ClampedArray|Int16Array|Uint16Array|Int32Array|Uint32Array|Float32Array|Float64Array|BigInt64Array|BigUint64Array|ArrayBuffer|DataView|TextEncoder|TextDecoder|Buffer";
const CODECS: &str = "TextEncoder|TextDecoder";

/// Keep the entire view family when code can discover its globals indirectly.
/// Otherwise the adapters only need the shared constructors, installed first.
#[cfg(feature = "aot-dynamic")]
pub(super) fn prelude(sources: &[&str]) -> String {
    let mentions = |trigger: &str| trigger.split('|').any(|t| sources.iter().any(|text| text.contains(t)));
    let all_views = mentions(VIEWS) && mentions("globalThis|__host|this|eval|Function");
    // Strict, as built-in functions are: `this` is what they were called on, never the globals.
    let parts = PRELUDE.iter().filter(|(trigger, _)| {
        if all_views && matches!(*trigger, "DataView" | CODECS | "Buffer") { return true; }
        if *trigger == "Buffer" {
            return sources.iter().any(|text| text.match_indices("Buffer").any(|(at, _)| !text[..at].ends_with("Array")));
        }
        mentions(trigger)
    });
    let mut code = String::new();
    for (trigger, part) in parts {
        // The same decorator installer receives the realm's original operations in bytecode. It fills a table of its
        // own: whoever is passed the globals could change any of them, and then no global is known any more.
        if *trigger == "@" {
            code.push_str("(function () {\n  const made = {};\n");
            code.push_str(part);
            code.push_str("(made, __host.defineProperty, Object.create, __host.rapply, Symbol.metadata, String, TypeError);\n");
            for (name, _) in HELPERS.iter().filter(|(_, t)| t == trigger) {
                code.push_str(&format!("  __host.globals()['{name}'] = made['{name}'];\n"));
            }
            code.push_str("})();\n");
        } else {
            code.push_str(part);
        }
    }
    if code.is_empty() { code } else { format!("'use strict'; {code}") }
}

#[cfg(all(test, feature = "aot-dynamic"))]
#[test]
fn typed_array_prelude_keeps_only_reachable_adapters() {
    for (source, expected) in [
        ("new Float64Array(4)", [false, false, false]),
        ("new DataView(new ArrayBuffer(8))", [true, false, false]),
        ("new TextEncoder()", [false, true, false]),
        ("Buffer.from([1])", [false, false, true]),
        ("new Uint8Array(4); globalThis[key]", [true, true, true]),
    ] {
        let js = prelude(&[source]);
        assert!(js.contains("host.typedNew"));
        assert_eq!(["g.DataView =", "g.TextEncoder =", "g.Buffer ="].map(|s| js.contains(s)), expected, "{source}");
    }
}

/// JavaScript for library parts no intrinsic covers. A part is compiled into a program that
/// mentions its trigger.
pub(super) const PRELUDE: &[(&str, &str)] = &[
    (
        "arguments",
        r#"(function () {
  const create = Object.create, define = __host.defineProperty, iterator = Symbol.iterator;
  const proto = {};
  proto[iterator] = function () {
    const o = this;
    let i = 0;
    const it = { next() { return i < o.length ? { value: o[i++], done: false } : { value: undefined, done: true }; } };
    it[iterator] = function () { return this; };
    return it;
  };
  __host.globals()['%arguments'] = function (list) {
    const o = create(proto);
    for (let i = 0; i < list.length; i++) o[i] = list[i];
    define(o, 'length', { value: list.length, writable: true, enumerable: false, configurable: true });
    return o;
  };
})();
"#,
    ),
    (
        "Error|catch",
        r#"(function (text, define) {
  const hidden = (o, key, value) => define(o, key, { value, writable: true, configurable: true, enumerable: false });
  Error.prototype = {};
  hidden(Error.prototype, 'message', '');
  hidden(Error.prototype, 'toString', function () { return this.message === '' ? this.name : this.name + ': ' + this.message; });
  // These are fresh own data properties. Building and reading a descriptor would also
  // consult inherited properties on a descriptor object after the program has started.
  Error.prototype['\0init'] = function (message, options) {
    if (message !== undefined) __host.addOwn(this, 'message', text(message));
    if (options !== undefined && options !== null && typeof options === 'object' && 'cause' in options) __host.addOwn(this, 'cause', options.cause);
  };
  const error = (kind, name) => {
    if (kind !== Error) kind.prototype = Object.create(Error.prototype);
    hidden(kind.prototype, 'constructor', kind);
    hidden(kind.prototype, 'name', name);
    kind.name = name;
  };
  error(Error, 'Error'); error(TypeError, 'TypeError'); error(RangeError, 'RangeError');
  error(ReferenceError, 'ReferenceError'); error(SyntaxError, 'SyntaxError');
  error(EvalError, 'EvalError'); error(URIError, 'URIError');
})(String, __host.defineProperty);
"#,
    ),
    (
        "Date",
        r#"(function () {
  const host = __host;
  const field = host.timeField, change = host.timeWith, read = host.timeParse, words = host.timeText, epoch = host.epoch;
  const floor = Math.floor, trunc = Math.trunc, num = Number, text = String, Bad = TypeError, Far = RangeError, convert = Symbol.toPrimitive, prim = host.toPrimitive;
  const time = '\0time', invalid = 'Invalid Date', zone = 'Coordinated Universal Time';
  const now = () => floor(epoch() * 1000);
  const clip = (t) => (t >= -8.64e15 && t <= 8.64e15 ? trunc(t) + 0 : NaN);
  const of = (date, method) => {
    const t = date[time];
    if (typeof t !== 'number') {
      if (method === undefined) throw new Bad('this is not a Date object.');
      throw new Bad('Method Date.prototype.' + method + ' called on incompatible receiver ' + (typeof date === 'object' ? '[object Object]' : text(date)));
    }
    return t;
  };
  const show = (date, form, method) => { const shown = words(of(date, method), form, zone); return shown === undefined ? invalid : shown; };
  const set = (date, first, most, given) => {
    const t = of(date);
    if (given.length > most) given.length = most;
    if (given.length === 0) given[0] = NaN;
    for (let i = 0; i < given.length; i++) given[i] = num(given[i]);
    if (t !== t && first !== 0) return t;
    return date[time] = change(t === t ? t : 0, first, given);
  };
  const full = (year) => { const y = trunc(year); return y >= 0 && y <= 99 ? 1900 + y : year; };
  const utc = (given) => {
    if (given.length > 7) given.length = 7;
    for (let i = 0; i < given.length; i++) given[i] = num(given[i]);
    given[0] = given.length === 0 ? NaN : full(given[0]);
    return change(0, 0, given);
  };
  // As people in the United States write them, whatever locale is asked for.
  const day = (t) => field(t, 1) + 1 + '/' + field(t, 2) + '/' + field(t, 0);
  const two = (n) => (n < 10 ? '0' : '') + n;
  const clock = (t) => { const hour = field(t, 3); return (hour % 12 || 12) + ':' + two(field(t, 4)) + ':' + two(field(t, 5)) + (hour < 12 ? ' AM' : ' PM'); };
  function Date(year, month, date, hours, minutes, seconds, ms) {
    if (new.target === undefined) return words(now(), 3, zone);
    const count = arguments.length;
    let value;
    if (count === 0) value = now();
    else if (count === 1) {
      const given = typeof year === 'object' && year !== null ? (typeof year[time] === 'number' ? year[time] : prim(year, 'default')) : year;
      value = typeof given === 'string' ? read(given) : clip(num(given));
    } else {
      const given = [year, month, date, hours, minutes, seconds, ms];
      if (count < 7) given.length = count;
      value = utc(given);
    }
    this[time] = value;
  }
  class Methods {
    getTime() { return of(this); }
    valueOf() { return of(this); }
    getFullYear() { return field(of(this), 0); }
    getMonth() { return field(of(this), 1); }
    getDate() { return field(of(this), 2); }
    getHours() { return field(of(this), 3); }
    getMinutes() { return field(of(this), 4); }
    getSeconds() { return field(of(this), 5); }
    getMilliseconds() { return field(of(this), 6); }
    getDay() { return field(of(this), 7); }
    getUTCFullYear() { return field(of(this), 0); }
    getUTCMonth() { return field(of(this), 1); }
    getUTCDate() { return field(of(this), 2); }
    getUTCHours() { return field(of(this), 3); }
    getUTCMinutes() { return field(of(this), 4); }
    getUTCSeconds() { return field(of(this), 5); }
    getUTCMilliseconds() { return field(of(this), 6); }
    getUTCDay() { return field(of(this), 7); }
    getYear() { return field(of(this), 0) - 1900; }
    getTimezoneOffset() { const t = of(this); return t === t ? 0 : t; }
    setTime(ms) { of(this); return this[time] = clip(num(ms)); }
    setFullYear(...given) { return set(this, 0, 3, given); }
    setMonth(...given) { return set(this, 1, 2, given); }
    setDate(...given) { return set(this, 2, 1, given); }
    setHours(...given) { return set(this, 3, 4, given); }
    setMinutes(...given) { return set(this, 4, 3, given); }
    setSeconds(...given) { return set(this, 5, 2, given); }
    setMilliseconds(...given) { return set(this, 6, 1, given); }
    setUTCFullYear(...given) { return set(this, 0, 3, given); }
    setUTCMonth(...given) { return set(this, 1, 2, given); }
    setUTCDate(...given) { return set(this, 2, 1, given); }
    setUTCHours(...given) { return set(this, 3, 4, given); }
    setUTCMinutes(...given) { return set(this, 4, 3, given); }
    setUTCSeconds(...given) { return set(this, 5, 2, given); }
    setUTCMilliseconds(...given) { return set(this, 6, 1, given); }
    setYear(year) { return set(this, 0, 1, [full(num(year))]); }
    toISOString() {
      const shown = words(of(this, 'toISOString'), 0);
      if (shown === undefined) throw new Far('Invalid time value');
      return shown;
    }
    toJSON(key) {
      const t = prim(this, 'number');
      return typeof t === 'number' && t - t !== 0 ? null : this.toISOString();
    }
    toDateString() { return show(this, 1, 'toDateString'); }
    toTimeString() { return show(this, 2, 'toTimeString'); }
    toString() { return show(this, 3, 'toString'); }
    toUTCString() { return show(this, 4, 'toUTCString'); }
    toLocaleDateString() { const t = of(this, 'toLocaleDateString'); return t === t ? day(t) : invalid; }
    toLocaleTimeString() { const t = of(this, 'toLocaleTimeString'); return t === t ? clock(t) : invalid; }
    toLocaleString() { const t = of(this, 'toLocaleString'); return t === t ? day(t) + ', ' + clock(t) : invalid; }
    [convert](hint) {
      if (this === null || typeof this !== 'object') throw new Bad('Date.prototype[Symbol.toPrimitive] called on non-object');
      if (hint !== 'number' && hint !== 'string' && hint !== 'default') throw new Bad('Invalid hint: ' + (typeof hint === 'object' && hint !== null || typeof hint === 'function' ? '[object Object]' : text(hint)));
      return prim(this, hint === 'number' ? hint : 'string', true);
    }
  }
  const hidden = (on, name, value) => host.defineProperty(on, name, { value, writable: true, enumerable: false, configurable: true });
  Date.prototype = Methods.prototype;
  hidden(Date.prototype, 'constructor', Date);
  hidden(Date.prototype, 'toGMTString', Date.prototype.toUTCString);
  hidden(Date, 'now', now);
  hidden(Date, 'UTC', (...given) => utc(given));
  hidden(Date, 'parse', (shown) => read(text(shown)));
  host.globals().Date = Date;
})();
"#,
    ),
    (
        "AggregateError",
        r#"(function () {
  const from = Array.from;
  class AggregateError extends Error {
    constructor(errors, message, options) {
      super(message, options);
      this.errors = from(errors);
    }
  }
  __host.defineProperty(AggregateError.prototype, 'name', { value: 'AggregateError', writable: true, configurable: true });
  __host.globals().AggregateError = AggregateError;
})();
"#,
    ),
    (
        "SuppressedError|using ",
        r#"(function () {
  class SuppressedError extends Error {
    constructor(error, suppressed, message) {
      super(message);
      this.error = error;
      this.suppressed = suppressed;
    }
  }
  __host.defineProperty(SuppressedError.prototype, 'name', { value: 'SuppressedError', writable: true, configurable: true });
  __host.globals().SuppressedError = SuppressedError;
})();
"#,
    ),
    (
        "JSON.stringify",
        r#"(function () {
  const host = __host;
  const parse = host.jsonParse;
  const stringify = host.jsonStringify;
  host.globals().JSON = {
    parse: function (text, reviver) { return parse(text, reviver); },
    stringify: function (value, replacer, indent) { return stringify(value, replacer, indent, undefined, undefined, 'toJSON'); },
  };
})();
"#,
    ),
    (
        "new String|new Number|new Boolean|Array.prototype|String.prototype|Number.prototype|Map.prototype|Set.prototype|Promise.prototype|Boolean.prototype|Function.prototype|Object.prototype|getPrototypeOf|isPrototypeOf|.constructor|instanceof Object|instanceof Function|instanceof Array|instanceof Map|instanceof Set|instanceof Promise|extends Array|extends Map|extends Set|extends Promise|extends Object|extends String|extends Number|extends Boolean",
        r#"(function () {
  const g = __host.globals(), host = __host;
  const array = Array.isArray, create = Object.create, owns = Object.hasOwn, iterator = Symbol.iterator;
  const text = String, num = Number, bool = Boolean, ErrorClass = Error, label = host.label;
  // Used without the host in front: a call that spreads lets its receiver out of sight, and with it every global.
  const bind = host.bind, radix = host.radix;
  // Members of the library do not show when a program enumerates.
  const hidden = (table, name, value) => { host.defineProperty(table, name, { value, writable: true, enumerable: false, configurable: true }); };
  // Named one by one: a computed name could be any global, and then no global is known any more.
  const made = (table) => (table === undefined ? {} : table);
  const tables = [
    g['\0builtin0'] = made(g['\0builtin0']), g['\0builtin1'] = made(g['\0builtin1']), g['\0builtin2'] = made(g['\0builtin2']),
    g['\0builtin3'] = made(g['\0builtin3']), g['\0builtin4'] = made(g['\0builtin4']), g['\0builtin5'] = made(g['\0builtin5']),
    undefined, g['\0builtin7'] = made(g['\0builtin7']), undefined, g['\0builtin9'] = made(g['\0builtin9']), g['\0builtin10'] = made(g['\0builtin10']),
  ];
  const ext = (kind) => tables[kind];
  Array.prototype = ext(1);
  String.prototype = ext(0);
  Number.prototype = ext(5);
  Boolean.prototype = ext(10);
  Map.prototype = ext(2);
  Set.prototype = ext(3);
  Promise.prototype = ext(7);
  Function.prototype = ext(4);
  const listed = (o) => {
    if (array(o)) return o;
    const out = [];
    for (let i = 0; i < o.length; i++) out[out.length] = o[i];
    return out;
  };
  const internal = (key) => typeof key === 'string' && host.unit(key, 0) === 0;
  hidden(ext(1), '%get', function (key) {
    if (internal(key) || !owns(host.listMethods, key)) return undefined;
    const run = host.listMethods[key];
    return function (...args) { return run(listed(this), ...args); };
  });
  hidden(ext(0), '%get', function (key) {
    if (internal(key) || !owns(host.textMethods, key)) return undefined;
    const run = host.textMethods[key];
    const alone = key === 'trim' || key === 'trimStart' || key === 'trimEnd' || key === 'toUpperCase' || key === 'toLowerCase';
    // The prototype is an empty text itself.
    return function (...args) {
      const v = this === ext(0) ? '' : text(this);
      return alone ? run(v) : run(v, ...args);
    };
  });
  const functions = {
    call: function (self, ...args) { return host.rapply(this, self, args); },
    apply: function (self, args) { return host.rapply(this, self, args); },
    bind: function (self, ...args) { return bind(this, self, ...args); },
  };
  hidden(ext(4), '%get', function (key) { return internal(key) || !owns(functions, key) ? undefined : functions[key]; });
  Object.prototype = ext(9);
  // How the library goes over its values. The runtime looks here from when a program puts something else there.
  const steps = (table, make) => { hidden(table, iterator, make); host.watch(table, iterator); };
  steps(ext(0), function () { return host.steps(text(this)); });
  steps(ext(1), function () { return host.steps(listed(this)); });
  steps(ext(2), function () { return host.stepPairs(this); });
  steps(ext(3), function () { return host.steps(this); });
  // The namespaces are only used by name here: whatever keeps one could change it.
  const boxed = (table, empty, convert, iterates) => {
    class Boxed {
      valueOf() { return this['\0value']; }
      toString(...args) { const value = this['\0value']; return typeof value === 'number' ? radix(value, ...args) : text(value); }
      toJSON() { return this['\0value']; }
      ['%get'](key) {
        if (internal(key)) return undefined;
        const value = this['\0value'], found = value[key];
        return typeof found === 'function' ? function (...args) { return host.rapply(found, value, args); } : found;
      }
    }
    if (iterates) Boxed.prototype[iterator] = function () { return host.steps(this['\0value']); };
    Object.setPrototypeOf(Boxed.prototype, table);
    return function (...args) {
      const value = args.length === 0 ? empty : convert(args[0]);
      const made = iterates ? host.toObject(value, Boxed.prototype) : create(Boxed.prototype);
      made['\0value'] = value;
      return made;
    };
  };
  String['%construct'] = boxed(ext(0), '', text, true);
  Number['%construct'] = boxed(ext(5), 0, num, false);
  Boolean['%construct'] = boxed(ext(10), false, bool, false);
  const members = {
    toString() {
      const v = this, given = v === undefined || v === null ? v : v[Symbol.toStringTag];
      let tag = typeof given === 'string' ? given : label(v, true);
      if (tag === undefined) tag = v instanceof ErrorClass ? 'Error' : owns(v, '\0time') ? 'Date' : owns(v, '\0value') ? label(v['\0value'], true) : 'Object';
      return '[object ' + tag + ']';
    },
    hasOwnProperty(k) { return owns(this, k); },
    propertyIsEnumerable(k) { const found = host.entry(this, k); return found !== undefined && found[0]; },
    valueOf() { return this; },
    toLocaleString() { return text(this); },
  };
  for (const k of host.keys(members)) hidden(Object.prototype, k, members[k]);
})();
"#,
    ),
    (
        // Who reads a constructor from a value gets the namespace itself, so only programs that may do so have them.
        ".constructor|constructor'|constructor\"|constructor`|constructor}|constructor }|constructor,|constructor:|getOwnPropertyNames|ownKeys",
        r#"(function () {
  const g = __host.globals();
  // The part before this one makes the tables.
  if (g['\0builtin9'] === undefined) return;
  const hidden = (table, value) => { __host.defineProperty(table, 'constructor', { value, writable: true, enumerable: false, configurable: true }); };
  hidden(g['\0builtin0'], String);
  hidden(g['\0builtin1'], Array);
  hidden(g['\0builtin2'], Map);
  hidden(g['\0builtin3'], Set);
  hidden(g['\0builtin4'], Function);
  hidden(g['\0builtin5'], Number);
  hidden(g['\0builtin7'], Promise);
  hidden(g['\0builtin9'], Object);
  hidden(g['\0builtin10'], Boolean);
})();
"#,
    ),
    (
        "isNaN|isFinite",
        r#"(function () {
  const g = __host.globals();
  const num = Number, nan = num.isNaN, finite = num.isFinite;
  g.isNaN = (v) => nan(num(v));
  g.isFinite = (v) => finite(num(v));
})();
"#,
    ),
    (
        "toString",
        r#"(function () {
  const g = __host.globals();
  if (g['\0builtin4'] === undefined) g['\0builtin4'] = {};
  const source = __host.functionSource;
  const show = function () {
    const text = source(this);
    return text === undefined ? 'function ' + this.name + '() { [native code] }' : text;
  };
  __host.defineProperty(g['\0builtin4'], 'toString', { value: show, writable: true, enumerable: false, configurable: true });
})();
"#,
    ),
    (
        "queueMicrotask",
        "(function (resolve, then) { __host.globals().queueMicrotask = function (f) { then(resolve(), f); }; })(Promise.resolve, __host.then);\n",
    ),
    ("globalThis", "__host.globals().globalThis = __host.globals();\n"),
    (
        "performance",
        "(function () {\n\
           const host = __host;\n\
           const start = host.monotonic();\n\
           host.globals().performance = { timeOrigin: host.epoch() * 1000, now: () => (host.monotonic() - start) * 1000 };\n\
         })();\n",
    ),
    (
        "WeakMap|WeakSet|WeakRef|FinalizationRegistry",
        r#"(function () {
  const g = __host.globals();
  const host = __host, NewMap = Map, NewSet = Set, setProto = host.setProto, Bad = TypeError;
  // What the program cannot make again, so that a collection can tell when nobody has it any more.
  const unique = (v) => typeof v === 'object' ? v !== null : typeof v === 'function' || typeof v === 'symbol';
  // The constructors must look up the adder on the new collection.
  g.WeakMap = class WeakMap {
    constructor(entries) {
      const m = new NewMap();
      setProto(m, WeakMap.prototype);
      if (entries !== undefined && entries !== null) {
        const add = m.set;
        for (const e of entries) __host.rapply(add, m, [e[0], e[1]]);
      }
      return m;
    }
    set(key, value) {
      if (!unique(key)) throw new Bad('Invalid value used as weak map key');
      return host.mapSet(this, key, value);
    }
  };
  const tagged = (made, name) => host.defineProperty(made.prototype, Symbol.toStringTag, { value: name, configurable: true });
  tagged(g.WeakMap, 'WeakMap');
  __host.defineProperty(g.WeakMap.prototype, '%weak', { value: 'k', configurable: true });
  g.WeakSet = class WeakSet {
    constructor(items) {
      const s = new NewSet();
      setProto(s, WeakSet.prototype);
      if (items !== undefined && items !== null) {
        const add = s.add;
        for (const x of items) __host.rapply(add, s, [x]);
      }
      return s;
    }
    add(value) {
      if (!unique(value)) throw new Bad('Invalid value used in weak set');
      return host.setAdd(this, value);
    }
  };
  tagged(g.WeakSet, 'WeakSet');
  __host.defineProperty(g.WeakSet.prototype, '%weak', { value: 'k', configurable: true });
  g.WeakRef = class WeakRef {
    constructor(target) {
      if (!unique(target)) throw new Bad('Invalid value used as WeakRef target');
      const o = {};
      setProto(o, WeakRef.prototype);
      o.target = target;
      return o;
    }
    deref() { return this.target; }
  };
  tagged(g.WeakRef, 'WeakRef');
  __host.defineProperty(g.WeakRef.prototype, '%weak', { value: 'v', configurable: true });
  g.FinalizationRegistry = class FinalizationRegistry { constructor(callback) {} register() {} unregister() { return false; } };
})();
"#,
    ),
    (
        "setTimeout|setInterval|setImmediate|clearTimeout|clearInterval|clearImmediate",
        r#"(function () {
  const g = __host.globals();
  const timer = __host.timer, max = Math.max, num = Number;
  const start = (f, ms, args, repeat) => {
    const t = { cancelled: false };
    const loop = async () => {
      do {
        await timer(max(num(ms) || 0, repeat ? 1 : 0));
        if (t.cancelled) return;
        f(...args);
      } while (repeat && !t.cancelled);
    };
    loop();
    return t;
  };
  const clear = (t) => { if (t !== undefined && t !== null) t.cancelled = true; };
  g.setTimeout = (f, ms, ...args) => start(f, ms, args, false);
  g.setInterval = (f, ms, ...args) => start(f, ms, args, true);
  g.setImmediate = (f, ...args) => start(f, 0, args, false);
  g.clearTimeout = clear;
  g.clearInterval = clear;
  g.clearImmediate = clear;
})();
"#,
    ),
    (
        "Proxy|Reflect",
        r#"(function () {
  const g = __host.globals();
  const array = Array.isArray, Bad = TypeError, text = String;
  const named = (key) => typeof key === 'string' || typeof key === 'symbol' ? key : text(key);
  const PF = {};
  PF['%call'] = function (...args) { const h = this['\0h'], t = this['\0t']; return h.apply !== undefined ? h.apply(t, undefined, args) : t(...args); };
  PF['%construct'] = function (...args) { const h = this['\0h'], t = this['\0t']; return h.construct !== undefined ? h.construct(t, args, this) : new t(...args); };
  const P = {
    '%get': function (key) { const h = this['\0h'], t = this['\0t']; return h.get !== undefined ? h.get(t, key, this) : t[key]; },
    '%delete': function (key) { const h = this['\0h'], t = this['\0t']; return h.deleteProperty !== undefined ? !!h.deleteProperty(t, named(key)) : delete t[key]; },
    '%has': function (key) { const h = this['\0h'], t = this['\0t']; return h.has !== undefined ? !!h.has(t, named(key)) : key in t; },
    [Symbol.iterator]: function () {
      const h = this['\0h'], t = this['\0t'];
      if (array(t)) return t;
      return h.ownKeys !== undefined ? h.ownKeys(t) : keysOf(t);
    },
    '%set': function (key, value) {
      const h = this['\0h'], t = this['\0t'];
      if (h.set === undefined) t[key] = value;
      else if (!h.set(t, key, value, this)) throw new Bad("'set' on proxy: trap returned falsish for property '" + text(key) + "'");
    },
  };
  const host = __host;
  const keys = host.keys, protoOf = host.getProto, setProto = host.setProto;
  setProto(PF, P);
  const keysOf = function (o) {
    const h = o !== null && typeof o === 'object' ? o['\0h'] : undefined;
    if (h === undefined) return keys(o);
    return h.ownKeys !== undefined ? h.ownKeys(o['\0t']) : keys(o['\0t']);
  };
  Object.keys = keysOf;
  const entries = host.entries, values = host.values;
  const proxied = (o) => o !== null && typeof o === 'object' && o['\0h'] !== undefined;
  Object.entries = function (o) { return proxied(o) ? host.listMap(keysOf(o), (k) => [k, o[k]]) : entries(o); };
  Object.values = function (o) { return proxied(o) ? host.listMap(keysOf(o), (k) => o[k]) : values(o); };
  Object.getPrototypeOf = function (o) {
    const h = o !== null && typeof o === 'object' ? o['\0h'] : undefined;
    if (h === undefined) return protoOf(o);
    return h.getPrototypeOf !== undefined ? h.getPrototypeOf(o['\0t']) : protoOf(o['\0t']);
  };
  Object.setPrototypeOf = function (o, p) {
    const h = o !== null && typeof o === 'object' ? o['\0h'] : undefined;
    if (h === undefined) return setProto(o, p);
    if (h.setPrototypeOf !== undefined) h.setPrototypeOf(o['\0t'], p); else setProto(o['\0t'], p);
    return o;
  };
  g.Proxy = class Proxy {
    constructor(target, handler) {
      const p = { '\0t': target, '\0h': handler };
      setProto(p, typeof target === 'function' ? PF : P);
      return p;
    }
    static revocable(target, handler) {
      const proxy = new Proxy(target, handler);
      return { proxy, revoke() { proxy['\0h'] = { get() { throw new Bad('Cannot perform operation on a revoked proxy'); } }; } };
    }
  };
})();
"#,
    ),
    (
        "yield|Iterator",
        r#"(function () {
  const g = __host.globals();
  function* iter_map(it, f) { let i = 0; for (const x of it) yield f(x, i++); }
  function* iter_filter(it, f) { let i = 0; for (const x of it) if (f(x, i++)) yield x; }
  function* iter_take(it, n) { if (n <= 0) return; let i = 0; for (const x of it) { yield x; if (++i >= n) return; } }
  function* iter_drop(it, n) { let i = 0; for (const x of it) { if (i++ >= n) yield x; } }
  function* iter_flatMap(it, f) { let i = 0; for (const x of it) yield* f(x, i++); }
  g['\0builtin11'] = {
    map(f) { return iter_map(this, f); },
    filter(f) { return iter_filter(this, f); },
    take(n) { return iter_take(this, n); },
    drop(n) { return iter_drop(this, n); },
    flatMap(f) { return iter_flatMap(this, f); },
    toArray() { const out = []; for (const x of this) out[out.length] = x; return out; },
    forEach(f) { let i = 0; for (const x of this) f(x, i++); },
    some(f) { let i = 0; for (const x of this) if (f(x, i++)) return true; return false; },
    every(f) { let i = 0; for (const x of this) if (!f(x, i++)) return false; return true; },
    find(f) { let i = 0; for (const x of this) if (f(x, i++)) return x; return undefined; },
    reduce(f, ...rest) {
      let acc = rest[0], first = rest.length === 0, i = 0;
      for (const x of this) { if (first) { acc = x; first = false; } else acc = f(acc, x, i); i++; }
      return acc;
    },
  };
  g['\0builtin6'] = g['\0builtin11'];
  g.Iterator = { from(x) { return (function* () { yield* x; })(); } };
})();
"#,
    ),
    (
        "fromAsync",
        r#"Array.fromAsync = async function (source, f) {
  const out = [];
  let i = 0;
  for await (const x of source) { out[out.length] = f !== undefined ? await f(x, i) : x; i++; }
  return out;
};
"#,
    ),
    (
        "console.group|console.count|console.time|console.assert|console.table|console.dir|console.trace|console.log.apply",
        r#"(function () {
  const out = console.log, err = console.error, host = __host, text = String, floor = Math.floor;
  const now = () => floor(host.epoch() * 1000);
  let indent = '';
  const counts = {};
  const started = {};
  const emit = (a) => { if (indent === '') out(...a); else if (typeof a[0] === 'string') out(indent + a[0], ...host.listSlice(a, 1)); else out(indent + text(a[0]), ...host.listSlice(a, 1)); };
  console.log = (...a) => emit(a);
  console.info = (...a) => emit(a);
  console.debug = (...a) => emit(a);
  console.dir = (v) => emit([v]);
  console.group = (...a) => { if (a.length > 0) emit(a); indent += '  '; };
  console.groupEnd = () => { indent = host.textSlice(indent, 2); };
  console.count = (label = 'default') => { counts[label] = (counts[label] || 0) + 1; emit([label + ': ' + counts[label]]); };
  console.countReset = (label = 'default') => { counts[label] = 0; };
  console.assert = (c, ...a) => { if (!c) err('Assertion failed' + (a.length > 0 ? ': ' : ''), ...a); };
  console.time = (label = 'default') => { started[label] = now(); };
  console.timeEnd = (label = 'default') => { emit([label + ': ' + (now() - started[label]) + 'ms']); };
  console.timeLog = console.timeEnd;
  console.trace = (...a) => err('Trace', ...a);
  console.table = (v) => emit([host.jsonStringify(v, undefined, undefined, undefined, undefined, 'toJSON')]);
})();
"#,
    ),
    (
        "groupBy",
        r#"(function () {
  const NewMap = Map, get = __host.mapGet, set = __host.mapSet;
  Object.groupBy = function (items, f) {
    const o = {};
    let i = 0;
    for (const x of items) {
      const k = f(x, i++);
      let group = o[k];
      if (group === undefined) { group = []; o[k] = group; }
      group[group.length] = x;
    }
    return o;
  };
  Map.groupBy = function (items, f) {
    const m = new NewMap();
    let i = 0;
    for (const x of items) {
      const k = f(x, i++);
      let group = get(m, k);
      if (group === undefined) { group = []; set(m, k, group); }
      group[group.length] = x;
    }
    return m;
  };
})();
"#,
    ),
    (
        "withResolvers",
        r#"(function () {
  const NewPromise = Promise;
  Promise.withResolvers = function () { let resolve, reject; const promise = new NewPromise((a, b) => { resolve = a; reject = b; }); return { promise, resolve, reject }; };
})();
"#,
    ),
    (
        "String.raw",
        r#"(function () {
  const text = String;
  String.raw = function (strings, ...subs) { const raw = strings.raw === undefined ? strings : strings.raw; let out = ''; for (let i = 0; i < raw.length; i++) { out += raw[i]; if (i + 1 < raw.length && i < subs.length) out += text(subs[i]); } return out; };
})();
"#,
    ),
    (
        "structuredClone",
        r#"(function () {
  const array = Array.isArray, NewMap = Map, NewSet = Set, keys = Object.keys, host = __host;
  __host.globals().structuredClone = function clone(v) {
    if (v === null || typeof v !== 'object') return v;
    if (array(v)) return host.listMap(v, clone);
    if (typeof v.get === 'function' && v.size !== undefined) { const m = new NewMap(); host.eachEntry(v, (x, k) => host.mapSet(m, clone(k), clone(x))); return m; }
    if (v.size !== undefined && typeof v.has === 'function') { const s = new NewSet(); host.eachEntry(v, (x) => host.setAdd(s, clone(x))); return s; }
    const o = {}; for (const k of keys(v)) o[k] = clone(v[k]); return o;
  };
})();
"#,
    ),
    (
        "encodeURI|decodeURI",
        r#"const __uri = __host.globals();
__uri.encodeURI = function (s) { return __host.uriEncode(s, ";,/?:@&=+$#"); };
__uri.decodeURI = function (s) { return __host.uriDecode(s, ";/?:@&=+$,#"); };
"#,
    ),
    (
        "getOwnPropertyNames|ownKeys|getOwnPropertyDescriptors|Reflect",
        r#"(function () {
  const names = Object.getOwnPropertyNames;
  Object.getOwnPropertyNames = function ownNames(o) {
    const h = typeof o === 'object' && o !== null ? o['\0h'] : undefined;
    if (h !== undefined) {
      if (h.ownKeys === undefined) return ownNames(o['\0t']);
      const found = [], keys = h.ownKeys(o['\0t']);
      for (let i = 0; i < keys.length; i++) if (typeof keys[i] === 'string') found[found.length] = keys[i];
      return found;
    }
    const found = names(o);
    if (typeof o === 'string') found[found.length] = 'length';
    return found;
  };
})();
"#,
    ),
    (
        "seal|preventExtensions|isSealed|isExtensible|Reflect|getOwnPropertyDescriptor|defineProperty|defineProperties",
        r#"(function () {
  const flags = __host.flags, frozen = Object.isFrozen;
  const real = (o) => typeof o === 'object' && o !== null;
  Object.preventExtensions = function prevent(o) {
    if (!real(o)) return o;
    const h = o['\0h'];
    if (h !== undefined) { if (h.preventExtensions !== undefined) h.preventExtensions(o['\0t']); else prevent(o['\0t']); return o; }
    flags(o, flags(o) | 1);
    return o;
  };
  Object.seal = function (o) { if (real(o) && o['\0h'] === undefined) flags(o, flags(o) | 17); return o; };
  Object.isExtensible = function extensible(o) {
    if (!real(o)) return false;
    const h = o['\0h'];
    if (h !== undefined) return h.isExtensible !== undefined ? !!h.isExtensible(o['\0t']) : extensible(o['\0t']);
    return !frozen(o) && (flags(o) & 1) === 0;
  };
  Object.isSealed = function (o) { return !real(o) || frozen(o) || (flags(o) & 17) === 17; };
})();
"#,
    ),
    (
        "getOwnPropertyDescriptor|defineProperty|defineProperties|Reflect",
        r#"(function () {
  const array = Array.isArray, frozen = Object.isFrozen, sealed = Object.isSealed, string = String;
  const names = Object.getOwnPropertyNames, symbols = Object.getOwnPropertySymbols;
  const keys = Object.keys, install = __host.defineProperty, Bad = TypeError;
  const named = (key) => typeof key === 'string' || typeof key === 'symbol' ? key : string(key);
  Object.defineProperty = function define(o, k, d) {
    const h = o['\0h'];
    if (h !== undefined) {
      if (h.defineProperty === undefined) return define(o['\0t'], k, d);
      if (!h.defineProperty(o['\0t'], named(k), d)) throw new Bad("'defineProperty' on proxy: trap returned falsish");
      return o;
    }
    return install(o, k, d);
  };
  const define = Object.defineProperty;
  Object.defineProperties = function (o, props) {
    const names = keys(props);
    for (let i = 0; i < names.length; i++) { const k = names[i]; define(o, k, props[k]); }
    return o;
  };
  Object.getOwnPropertyDescriptor = function descriptor(o, k) {
    const h = o['\0h'];
    if (h !== undefined) {
      if (h.getOwnPropertyDescriptor !== undefined) return h.getOwnPropertyDescriptor(o['\0t'], named(k));
      return descriptor(o['\0t'], k);
    }
    const entry = __host.entry(o, k), text = typeof o === 'string';
    if (entry === undefined) {
      if (typeof o === 'function') return k === 'name' || k === 'length' ? { value: o[k], writable: false, enumerable: false, configurable: true } : undefined;
      if (k === 'length' && (text || array(o))) return { value: o.length, writable: !text && !frozen(o), enumerable: false, configurable: false };
      return text && typeof k !== 'symbol' && o[k] !== undefined && string(o[k]).length === 1 ? { value: o[k], writable: false, enumerable: true, configurable: false } : undefined;
    }
    if (entry.length === 4 && entry[2] === false) {
      return { value: entry[1], writable: false, enumerable: entry[0], configurable: entry[3] && !sealed(o) };
    }
    const plain = typeof o === 'function', configurable = plain || !sealed(o);
    if (entry.length >= 3) {
      return { get: entry[1], set: entry[2], enumerable: entry[0], configurable: configurable && entry.length === 3 };
    }
    return { value: entry[1], writable: plain || !frozen(o), enumerable: entry[0], configurable };
  };
  const descriptor = Object.getOwnPropertyDescriptor;
  Object.getOwnPropertyDescriptors = function (o) {
    const all = {};
    const add = (keys) => { for (let i = 0; i < keys.length; i++) all[keys[i]] = descriptor(o, keys[i]); };
    add(names(o));
    add(symbols(o));
    return all;
  };
})();
"#,
    ),
    (
        "Reflect",
        r#"(function () {
  const g = __host.globals(), host = __host;
  const define = Object.defineProperty, descriptor = Object.getOwnPropertyDescriptor;
  const proto = Object.getPrototypeOf, setProto = Object.setPrototypeOf;
  const extensible = Object.isExtensible, prevent = Object.preventExtensions;
  const names = Object.getOwnPropertyNames, symbols = Object.getOwnPropertySymbols;
  const attempt = (f) => { try { f(); return true; } catch (e) { return false; } };
  g.Reflect = {
    get: (o, k, receiver) => host.rget(o, k),
    set: (o, k, v) => { try { return host.rset(o, k, v); } catch (e) { return false; } },
    has: (o, k) => host.rhas(o, k),
    apply: (f, thisArg, args) => host.rapply(f, thisArg, args),
    construct: (f, args, target = f) => host.rconstruct(f, args, target),
    deleteProperty: (o, k) => { try { return !!host.rdelete(o, k); } catch (e) { return false; } },
    defineProperty: (o, k, d) => attempt(() => define(o, k, d)),
    getOwnPropertyDescriptor: (o, k) => descriptor(o, k),
    getPrototypeOf: (o) => proto(o),
    setPrototypeOf: (o, p) => attempt(() => setProto(o, p)),
    isExtensible: (o) => extensible(o),
    preventExtensions: (o) => attempt(() => prevent(o)),
    ownKeys: (o) => {
      const h = o['\0h'];
      if (h !== undefined && h.ownKeys !== undefined) return h.ownKeys(o['\0t']);
      const out = names(o), extra = symbols(o);
      for (let i = 0; i < extra.length; i++) out[out.length] = extra[i];
      return out;
    },
  };
})();
"#,
    ),
    (
        VIEWS,
        r#"(function () {
  const host = __host;
  const g = host.globals();
  const all = [], Bad = TypeError;
  const make = (name, kind, bytes) => {
    const proto = {};
    // Constructing one runs none of this, but where that cannot be known.
    const C = host.typedConstructs({ [name]: function (a, offset, length) {
      if (new.target === undefined) throw new Bad("Constructor " + name + " requires 'new'");
      return host.typedNew(kind, a, offset, length, proto, 1);
    } }[name], kind, proto, 1);
    C.prototype = proto;
    host.defineProperty(proto, 'constructor', { value: C, writable: true, configurable: true });
    C.BYTES_PER_ELEMENT = bytes;
    host.defineProperty(proto, 'BYTES_PER_ELEMENT', { value: bytes });
    C.from = function (src, f, receiver) { return host.typedFrom(kind, src, f, proto, 1, receiver); };
    C.of = function (...items) { return host.typedFrom(kind, items, undefined, proto, 1); };
    all[all.length] = C;
    return C;
  };
  g.Int8Array = make('Int8Array', 0, 1);
  g.Uint8Array = make('Uint8Array', 1, 1);
  g.Uint8ClampedArray = make('Uint8ClampedArray', 2, 1);
  g.Int16Array = make('Int16Array', 3, 2);
  g.Uint16Array = make('Uint16Array', 4, 2);
  g.Int32Array = make('Int32Array', 5, 4);
  g.Uint32Array = make('Uint32Array', 6, 4);
  g.Float32Array = make('Float32Array', 8, 4);
  g.Float64Array = make('Float64Array', 9, 8);
  g.BigInt64Array = make('BigInt64Array', 10, 8);
  g.BigUint64Array = make('BigUint64Array', 11, 8);
  g.ArrayBuffer = function (n, opts) {
    const size = n === undefined ? 0 : +n;
    return host.bufNew(size, opts == null ? undefined : opts.maxByteLength);
  };
  g.ArrayBuffer['%buffer'] = true;
  g.ArrayBuffer.isView = function (x) { for (const C of all) if (x instanceof C) return true; return false; };
})();
"#,
    ),
    (
        "DataView",
        r#"(function () {
  const host = __host;
  const g = host.globals();
  const Range = RangeError;
  const rangeCheck = (view, p, n) => { if (p < 0 || p + n > view.byteLength) throw new Range('Offset is outside the bounds of the DataView'); };
  g.DataView = class DataView {
    constructor(buffer, offset, length) {
      const start = offset === undefined ? 0 : offset;
      this.buffer = buffer;
      this.byteOffset = start;
      this.byteLength = length === undefined ? host.bufLength(buffer) - start : length;
    }
  };
  host.defineProperty(g.DataView.prototype, Symbol.toStringTag, { value: 'DataView', configurable: true });
  for (const [name, kind, bytes] of [['Int8', 0, 1], ['Uint8', 1, 1], ['Int16', 3, 2], ['Uint16', 4, 2], ['Int32', 5, 4], ['Uint32', 6, 4], ['Float32', 8, 4], ['Float64', 9, 8], ['BigInt64', 10, 8], ['BigUint64', 11, 8]]) {
    host.defineProperty(g.DataView.prototype, 'get' + name, { writable: true, configurable: true, value: function (p, little) { rangeCheck(this, p, bytes); return host.typedGet(this.buffer, this.byteOffset + p, kind, !!little); } });
    host.defineProperty(g.DataView.prototype, 'set' + name, { writable: true, configurable: true, value: function (p, x, little) { rangeCheck(this, p, bytes); host.typedPut(this.buffer, this.byteOffset + p, kind, !!little, x); } });
  }
})();
"#,
    ),
    (
        CODECS,
        r#"(function () {
  const host = __host;
  const g = host.globals();
  const bytesProto = g.Uint8Array.prototype, Range = RangeError;
  const text = String;
  g.TextEncoder = class TextEncoder {
    constructor() { this.encoding = 'utf-8'; }
    encode(s) { return host.typedNew(1, host.bufFromText(s === undefined ? '' : text(s)), 0, undefined, bytesProto, 1); }
  };
  const labels = { 'utf-8': 'utf8', 'utf8': 'utf8', 'utf-16le': 'utf16le', 'utf-16': 'utf16le', 'latin1': 'latin1', 'iso-8859-1': 'latin1', 'ascii': 'ascii', 'us-ascii': 'ascii', 'windows-1252': 'latin1' };
  g.TextDecoder = class TextDecoder {
    constructor(label) {
      const name = label === undefined ? 'utf-8' : host.lower(text(label));
      if (labels[name] === undefined) throw new Range('The "' + label + '" encoding is not supported');
      this.encoding = name;
      this.enc = labels[name];
    }
    decode(x) {
      if (x === undefined) return '';
      const typed = x.buffer !== undefined;
      const start = typed ? x.byteOffset : 0;
      return host.bufEncode(typed ? x.buffer : x, this.enc, start, start + x.byteLength);
    }
  };
})();
"#,
    ),
    (
        "Buffer",
        r#"(function () {
  const host = __host;
  const g = host.globals();
  const bytesProto = g.Uint8Array.prototype, Range = RangeError;
  const proto = Object.create(bytesProto), min = Math.min, from = Array.from;
  const Buffer = host.typedConstructs(function Buffer(a, b, c) { return host.typedNew(1, a, b, c, proto, 1); }, 1, proto, 1);
  Buffer.prototype = proto;
  host.defineProperty(proto, 'constructor', { value: Buffer, writable: true, configurable: true });
  const fromText = (s, enc) => host.typedNew(1, host.bufDecode(s, enc), 0, undefined, proto, 1);
  Buffer.from = function (x, a, b) {
    if (typeof x === 'string') return fromText(x, a);
    if (x.byteLength !== undefined && x.buffer === undefined) return host.typedNew(1, x, a, b, proto, 1);
    return host.typedFrom(1, x, undefined, proto, 1);
  };
  Buffer.alloc = function (n, fill) { const r = host.typedNew(1, n, undefined, undefined, proto, 1); if (fill !== undefined) host.typedFill(r, fill); return r; };
  Buffer.allocUnsafe = Buffer.alloc;
  Buffer.isBuffer = function (x) { return x instanceof Buffer; };
  Buffer.byteLength = function (s, enc) { return typeof s === 'string' ? host.bufLength(host.bufDecode(s, enc)) : s.byteLength; };
  Buffer.concat = function (list) {
    const out = [];
    for (const b of list) for (let i = 0; i < b.length; i++) out[out.length] = b[i];
    return host.typedFrom(1, out, undefined, proto, 1);
  };
  proto.toString = function (encoding, start, end) {
    const from = start === undefined ? 0 : start;
    const to = end === undefined ? this.length : end;
    return host.bufEncode(this, encoding, from, to);
  };
  proto.toJSON = function () { return { type: 'Buffer', data: from(this) }; };
  proto.equals = function (other) { return host.typedCompare(this, other) === 0; };
  proto.slice = function (start, end) { return host.subarray(this, start, end); };
  proto.write = function (s, offset, length, enc) {
    const at = typeof offset === 'number' ? offset : 0;
    const bytes = host.typedNew(1, host.bufDecode(s, typeof offset === 'string' ? offset : typeof length === 'string' ? length : enc), 0, undefined, bytesProto, 1);
    const room = this.length - at;
    const n = min(bytes.length, room, typeof length === 'number' ? length : room);
    host.typedSet(this, host.subarray(bytes, 0, n), at);
    return n;
  };
  const readers = [['UInt8', 1, 1, null], ['Int8', 0, 1, null], ['UInt16', 4, 2, 1], ['Int16', 3, 2, 1], ['UInt32', 6, 4, 1], ['Int32', 5, 4, 1], ['Float', 8, 4, 1], ['Double', 9, 8, 1], ['BigInt64', 10, 8, 1], ['BigUInt64', 11, 8, 1]];
  for (const [name, kind, size, order] of readers) {
    for (const [suffix, little] of order === null ? [['', true]] : [['LE', true], ['BE', false]]) {
      const read = function (offset) {
        const at = offset === undefined ? 0 : offset;
        if (at < 0 || at + size > this.length) throw new Range('The value of "offset" is out of range.');
        return host.typedGet(this, at, kind, little);
      };
      const write = function (value, offset) {
        const at = offset === undefined ? 0 : offset;
        if (at < 0 || at + size > this.length) throw new Range('The value of "offset" is out of range.');
        host.typedPut(this, at, kind, little, value);
        return at + size;
      };
      proto['read' + name + suffix] = read;
      proto['write' + name + suffix] = write;
      proto['read' + name.replace('UInt', 'Uint') + suffix] = read;
      proto['write' + name.replace('UInt', 'Uint') + suffix] = write;
    }
  }
  g.Buffer = Buffer;
})();
"#,
    ),
    (
        "Symbol.for|Symbol.keyFor",
        r#"(function (symbol, Bad) {
  const named = (key) => symbol('\0for:' + key);
  Symbol['for'] = named;
  Symbol.keyFor = function (s) {
    if (typeof s !== 'symbol') throw new Bad('The argument is not a symbol');
    const key = s.description;
    return key !== undefined && named(key) === s ? key : undefined;
  };
})(Symbol['%symbol'], TypeError);
"#,
    ),
    (
        "fromEntries",
        "(function (Bad, text) { Object.fromEntries = function (entries) { const o = {}; for (const e of entries) { if (e === null || (typeof e !== 'object' && typeof e !== 'function')) throw new Bad('Iterator value ' + text(e) + ' is not an entry object'); o[e[0]] = e[1]; } return o; }; })(TypeError, String);\n",
    ),
    (
        "Object.is",
        "Object.is = function (a, b) { return a === b ? (a !== 0 || 1 / a === 1 / b) : (a !== a && b !== b); };\n",
    ),
    (
        "super",
        r#"(function () {
  const set = __host.rset, Bad = TypeError, text = String;
  __host.globals()['%setParent'] = function (parent, receiver, key, value, strict) {
    if (parent === null) throw new Bad('Cannot set properties of a null super base');
    if (!set(parent, key, value, receiver) && strict) throw new Bad("Cannot assign to read only property '" + text(key) + "'");
  };
})();
"#,
    ),
    (
        "@",
        r#"(function (g, define, create, apply, metadataKey, text, Bad) {
  const calls = (f) => typeof f === 'function';
  g['%decorate'] = function (decorators, value, kind, key, hidden, isStatic, initializers, metadata, own) {
    const transforms = [];
    const name = hidden !== undefined ? hidden : typeof key === 'number' ? text(key) : key;
    for (let i = decorators.length - 1; i >= 0; i--) {
      const decorator = decorators[i];
      if (!calls(decorator)) throw new Bad('decorator is not callable');
      const access = {};
      if (kind !== 'setter' && kind !== 'class') access.get = own === undefined ? function (o) { return o[key]; } : own.get;
      if (kind === 'setter' || kind === 'field' || kind === 'accessor') access.set = own === undefined ? function (o, v) { o[key] = v; } : own.set;
      const addInitializer = function (f) {
        if (!calls(f)) throw new Bad('addInitializer expects a callable');
        initializers[initializers.length] = f;
      };
      const context = { kind, name, static: isStatic, private: hidden !== undefined, access, addInitializer, metadata };
      const made = decorator(kind === 'accessor' ? { get: value.get, set: value.set } : value, context);
      if (made === undefined) continue;
      if (kind === 'accessor') {
        if (made === null || (typeof made !== 'object' && !calls(made))) throw new Bad('accessor decorator must return an object or undefined');
        if (calls(made.get)) value.get = made.get;
        if (calls(made.set)) value.set = made.set;
        if (calls(made.init)) transforms[transforms.length] = made.init;
      } else if (!calls(made)) {
        throw new Bad((kind === 'field' ? 'field ' : '') + 'decorator must return a function or undefined');
      } else if (kind === 'field') {
        transforms[transforms.length] = made;
      } else {
        value = made;
      }
    }
    if (kind === 'field') return transforms;
    if (kind === 'accessor') value.init = transforms;
    return value;
  };
  g['%transform'] = function (transforms, value, receiver) {
    for (let i = 0; i < transforms.length; i++) value = apply(transforms[i], receiver, [value]);
    return value;
  };
  g['%defineMetadata'] = function (target, metadata) {
    define(target, metadataKey, { value: metadata, writable: false, enumerable: false, configurable: true });
  };
  g['%runInitializers'] = function (list, receiver) {
    for (let i = 0; i < list.length; i++) apply(list[i], receiver, []);
  };
  g['%metadata'] = function (parent) {
    const inherited = parent === undefined || parent === null ? undefined : parent[metadataKey];
    return create(inherited === undefined ? null : inherited);
  };
})
"#,
    ),
    (
        "getPrototypeOf|isPrototypeOf",
        r#"(function () {
  const explicit = Object.getPrototypeOf, array = Array.isArray;
  const MapClass = Map, SetClass = Set, PromiseClass = Promise;
  const arr = Array.prototype, fn = Function.prototype, str = String.prototype;
  const num = Number.prototype, bool = Boolean.prototype, obj = Object.prototype;
  const map = Map.prototype, set = Set.prototype, promise = Promise.prototype;
  const g = __host.globals(), host = __host;
  // What the iterators over texts, lists, maps and sets inherit, watched as the ways to make them are.
  const steps = (table) => {
    host.defineProperty(table, 'next', { value: function () { return host.step(this); }, writable: true, enumerable: false, configurable: true });
    host.watch(table, 'next');
    if (g['\0builtin6'] !== undefined) host.setProto(table, g['\0builtin6']);
    return table;
  };
  g['\0builtin64'] = steps({});
  g['\0builtin65'] = steps({});
  g['\0builtin66'] = steps({});
  g['\0builtin67'] = steps({});
  const proto = function (v) {
    const own = explicit(v);
    if (own !== undefined) return own;
    if (array(v)) return arr;
    switch (typeof v) {
      case 'function': return fn;
      case 'string': return str;
      case 'number': return num;
      case 'boolean': return bool;
    }
    if (v instanceof MapClass) return map;
    if (v instanceof SetClass) return set;
    if (v instanceof PromiseClass) return promise;
    return v === obj ? null : obj;
  };
  Object.getPrototypeOf = Reflect.getPrototypeOf = proto;
  const inherits = function (o) {
    for (let p = proto(o); p !== undefined && p !== null; p = proto(p)) if (p === this) return true;
    return false;
  };
  host.defineProperty(obj, 'isPrototypeOf', { value: inherits, writable: true, enumerable: false, configurable: true });
})();
"#,
    ),
];
