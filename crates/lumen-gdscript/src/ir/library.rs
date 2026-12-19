//! GDScript's utility functions and builtin type methods as intrinsics.

#[cfg(any(feature = "aot-dynamic", test))]
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{Const, Global};

pub fn globals() -> Vec<(String, Global)> {
    let table: &[(&str, I)] = &[
        ("print", I::PrintJoined),
        ("prints", I::Print),
        ("printt", I::PrintTabs),
        ("printraw", I::Write),
        ("printerr", I::PrintError),
        ("str", I::TextJoined),
        ("len", I::Length),
        ("abs", I::Abs),
        ("absf", I::Abs),
        ("sign", I::Sign),
        ("signf", I::Sign),
        ("signi", I::Sign),
        ("absf", I::Abs),
        ("absi", I::Abs),
        ("mini", I::Min),
        ("maxi", I::Max),
        ("clampi", I::Clamp),
        ("floor", I::Floor),
        ("floorf", I::Floor),
        ("ceil", I::Ceil),
        ("ceilf", I::Ceil),
        ("round", I::RoundAway),
        ("roundf", I::RoundAway),
        ("sqrt", I::Sqrt),
        ("pow", I::Pow),
        ("exp", I::Exp),
        ("log", I::Log),
        ("sin", I::Sin),
        ("cos", I::Cos),
        ("tan", I::Tan),
        ("sinh", I::Sinh),
        ("cosh", I::Cosh),
        ("tanh", I::Tanh),
        ("asin", I::Asin),
        ("acos", I::Acos),
        ("atan", I::Atan),
        ("atan2", I::Atan2),
        ("fmod", I::Fmod),
        ("max", I::Max),
        ("maxf", I::Max),
        ("min", I::Min),
        ("minf", I::Min),
        ("clamp", I::Clamp),
        ("clampf", I::Clamp),
        ("lerp", I::Lerp),
        ("lerpf", I::Lerp),
        ("Array", I::ListFrom),
        ("bool", I::ToBool),
        ("String", I::ToText),
        ("StringName", I::ToSymbol),
        ("Dictionary", I::MapFrom),
        ("var_to_str", I::VariantText),
        ("is_inf", I::IsInfinite),
        ("remap", I::Remap),
        ("seed", I::RandomSeed),
        ("randf", I::RandomNext),
        ("randi_range", I::RandomIntBetween),
        ("randi", I::RandomBits),
        ("randf_range", I::RandomSpan),
        ("deg_to_rad", I::Radians),
        ("rad_to_deg", I::Degrees),
        ("posmod", I::FloorModInt),
        ("fposmod", I::FloorModFloat),
        ("wrapi", I::Wrap),
        ("wrapf", I::WrapFloat),
        ("wrap", I::Wrap),
        ("snapped", I::Snap),
        ("snappedf", I::SnapFloat),
        ("snappedi", I::SnapInt),
        ("inverse_lerp", I::InverseLerp),
        ("smoothstep", I::SmoothStep),
        ("move_toward", I::MoveToward),
        ("ease", I::Ease),
        ("pingpong", I::PingPong),
        ("cubic_interpolate", I::CubicInterpolate),
        ("nearest_po2", I::NearestPowerOfTwo),
        ("step_decimals", I::StepDecimals),
        ("is_nan", I::IsNan),
        ("is_finite", I::IsFinite),
        ("hash", I::Hash),
        ("ord", I::TextCodePointAt),
        ("char", I::TextFromUnits),
    ];
    table.iter().map(|&(n, i)| (n.to_owned(), Global::Value(Const::Native(i)))).collect()
}

/// Whether a utility function of that name is available.
pub fn is_global(name: &str) -> bool {
    globals().iter().any(|(n, _)| n == name) || super::UTILITIES.iter().any(|(n, _)| *n == name)
}

#[cfg(any(feature = "aot-dynamic", test))]
pub fn methods() -> Vec<(u8, &'static str, I)> {
    let list: &[(&str, I)] = &[
        ("size", I::Length),
        ("append", I::ListPush),
        ("push_back", I::ListPush),
        ("pop_back", I::ListPop),
        ("pop_front", I::ListShift),
        ("push_front", I::ListUnshift),
        ("insert", I::ListInsert),
        ("remove_at", I::ListRemoveAt),
        ("erase", I::ListRemoveValue),
        ("find", I::ListIndexOf),
        ("rfind", I::ListLastIndexOf),
        ("has", I::ListContains),
        ("reverse", I::ListReverse),
        ("sort", I::ListSort),
        ("duplicate", I::Duplicate),
        ("is_empty", I::IsEmpty),
        ("shuffle", I::ListShuffle),
        ("pick_random", I::ListPickRandom),
        ("bsearch", I::ListBisect),
        ("min", I::Min),
        ("max", I::Max),
        ("sort_custom", I::ListSort),
        ("get", I::ListAt),
        ("clear", I::ListClear),
        ("resize", I::ListResize),
        ("map", I::ListMap),
        ("filter", I::ListFilter),
        ("reduce", I::ListReduce),
        ("any", I::ListSome),
        ("all", I::ListEvery),
        ("slice", I::ListSlice),
        ("front", I::ListFirst),
        ("back", I::ListLast),
        ("append_array", I::ListExtend),
        ("fill", I::ListFill),
        ("count", I::ListCount),
        ("get_typed_builtin", I::TypeLabelValue),
        ("get_typed_script", I::TypeLabelClass),
        ("get_typed_class_name", I::TypeLabelClassName),
        ("is_typed", I::IsLabelled),
        ("assign", I::ListAssign),
        ("pop_at", I::ListRemoveAt),
        ("hash", I::Hash),
    ];
    let map: &[(&str, I)] = &[
        ("size", I::MapSize),
        ("keys", I::MapKeys),
        ("values", I::MapValues),
        ("has", I::MapHas),
        ("erase", I::MapDelete),
        ("get", I::MapGetOr),
        ("merge", I::MapMerge),
        ("duplicate", I::Duplicate),
        ("is_empty", I::IsEmpty),
        ("set", I::MapSet),
        ("clear", I::MapClear),
        ("get_or_add", I::MapSetDefault),
        ("has_all", I::MapHasAll),
        ("find_key", I::MapFindKey),
        ("merged", I::MapMerged),
        ("get_typed_key_builtin", I::TypeLabelKey),
        ("is_typed", I::IsLabelled),
        ("get_typed_value_builtin", I::TypeLabelValue),
        ("hash", I::Hash),
    ];
    let text: &[(&str, I)] = &[
        ("length", I::Length),
        ("to_upper", I::TextUpper),
        ("to_lower", I::TextLower),
        ("capitalize", I::TextTitleWords),
        ("substr", I::TextSubstring),
        ("find", I::TextFind),
        ("rfind", I::TextFindLast),
        ("replace", I::TextReplace),
        ("split", I::TextSplitFiltered),
        ("is_empty", I::IsEmpty),
        ("left", I::TextLeft),
        ("right", I::TextRight),
        ("casecmp_to", I::TextCompareCodes),
        ("nocasecmp_to", I::TextCompareFolded),
        ("naturalnocasecmp_to", I::TextCompareFolded),
        ("unicode_at", I::TextCodePointAt),
        ("is_valid_int", I::TextIsInteger),
        ("is_valid_float", I::TextIsReal),
        ("is_valid_identifier", I::TextIsIdentifier),
        ("is_valid_hex_number", I::TextIsHexNumber),
        ("hex_to_int", I::TextHexValue),
        ("bin_to_int", I::TextBinaryValue),
        ("to_snake_case", I::TextSnakeCase),
        ("to_camel_case", I::TextCamelCase),
        ("to_pascal_case", I::TextPascalCase),
        ("pad_zeros", I::TextPadZeros),
        ("pad_decimals", I::TextPadDecimals),
        ("lpad", I::TextPadFront),
        ("rpad", I::TextPadBack),
        ("erase", I::TextErase),
        ("get_slice", I::TextPieceAt),
        ("get_slice_count", I::TextPieceCount),
        ("quote", I::TextQuote),
        ("unquote", I::TextUnquote),
        ("strip_escapes", I::TextStripControls),
        ("is_subsequence_of", I::TextIsSubsequence),
        ("hash", I::TextHashCodes),
        ("match", I::TextWildcard),
        ("matchn", I::TextWildcardFolded),
        ("rsplit", I::TextSplitReverse),
        ("similarity", I::TextSimilarity),
        ("get_extension", I::PathExtension),
        ("get_basename", I::PathStem),
        ("get_file", I::PathFile),
        ("get_base_dir", I::PathDirectory),
        ("path_join", I::PathJoin),
        ("is_absolute_path", I::PathIsAbsolute),
        ("indent", I::TextIndent),
        ("containsn", I::TextContainsFolded),
        ("countn", I::TextCountFolded),
        ("findn", I::TextFindFolded),
        ("strip_edges", I::TextTrim),
        ("lstrip", I::TextTrimStart),
        ("rstrip", I::TextTrimEnd),
        ("begins_with", I::TextStartsWith),
        ("ends_with", I::TextEndsWith),
        ("contains", I::TextContains),
        ("repeat", I::TextRepeat),
        ("join", I::TextJoin),
        ("reverse", I::TextReverse),
        ("count", I::TextCount),
        ("insert", I::TextInsert),
        ("trim_prefix", I::TextTrimPrefix),
        ("trim_suffix", I::TextTrimSuffix),
        ("to_int", I::ParseInteger),
        ("to_float", I::ParseNumber),
    ];
    let signal: &[(&str, I)] = &[("emit", I::SignalEmit), ("connect", I::SignalConnect), ("get_name", I::SignalName)];
    let object: &[(&str, I)] = &[("set", I::SetAttribute), ("get", I::GetAttribute), ("emit_signal", I::SignalEmitNamed), ("is_valid", I::IsCallable), ("call", I::CallMethod)];
    let mut out = Vec::new();
    for (kind, table) in [
        (abi::ON_LIST, list),
        (abi::ON_MAP, map),
        (abi::ON_TEXT, text),
        (abi::ON_FUNCTION, &[("call", I::Invoke), ("callv", I::InvokeList), ("get_method", I::FunctionName), ("get_argument_count", I::FunctionArity), ("bind", I::BindTrailing), ("is_valid", I::IsCallable)][..]),
        (abi::ON_NIL, &[("is_valid", I::IsCallable)][..]),
        (abi::ON_OBJECT, signal),
        (abi::ON_OBJECT, object),
        (abi::ON_PROMISE, signal),
        (abi::ON_FIBER, signal),
    ] {
        out.extend(table.iter().map(|&(n, i)| (kind, n, i)));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use lumen_bind::{Host, Module, ModuleItems};

    use super::*;
    use crate::bind::Gd;
    use crate::builtins::array::array_methods;
    use crate::builtins::callable::{callable_methods, signal_methods};
    use crate::builtins::dict::dict_methods;
    use crate::builtins::object::object_methods;
    use crate::builtins::string::string_methods;
    use crate::builtins::utility::gd_utility;

    fn declared<M: Module<Gd>>() -> HashSet<&'static str> {
        ModuleItems::<Gd>::of::<M>()
            .functions
            .iter()
            .filter(|f| f.desc.exposed_to(Gd::NAME))
            .map(|f| f.desc.fixed_name(Gd::NAME).unwrap_or(f.desc.name))
            .collect()
    }

    #[test]
    fn every_name_is_declared_by_the_bindings() {
        let utility = declared::<gd_utility::Module>();
        for (name, _) in globals() {
            if matches!(name.as_str(), "Array" | "Dictionary" | "bool" | "String" | "StringName") {
                continue;
            }
            assert!(utility.contains(name.as_str()), "global {name} is not a declared utility function");
        }
        let tables = [
            (abi::ON_LIST, declared::<array_methods::Module>()),
            (abi::ON_MAP, declared::<dict_methods::Module>()),
            (abi::ON_TEXT, declared::<string_methods::Module>()),
            (abi::ON_FUNCTION, declared::<callable_methods::Module>()),
            (abi::ON_OBJECT, declared::<signal_methods::Module>()),
            (abi::ON_PROMISE, declared::<signal_methods::Module>()),
            (abi::ON_FIBER, declared::<signal_methods::Module>()),
            (abi::ON_OBJECT, declared::<object_methods::Module>()),
            (abi::ON_OBJECT, declared::<callable_methods::Module>()),
            (abi::ON_NIL, declared::<callable_methods::Module>()),
        ];
        for (kind, name, _) in methods() {
            let found = tables.iter().any(|(k, names)| *k == kind && names.contains(name));
            assert!(found, "method {name} of kind {kind} is not declared");
        }
    }
}
