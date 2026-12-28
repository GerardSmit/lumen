//! `Intl.Collator` (a locale-independent case-aware comparison; option surface complete).

use super::service::{
    brand_slot, get_option, install_supported_locales, instance_proto, read_locale_matcher,
    resolve_locale,
};
use super::{ab, arg, canonicalize_locale_list, coerce_options, make_service};
use crate::interpreter::Interp;
use crate::value::{set_builtin, set_data, Gc, Value};
use lumen_common::collate::{self, Options};

pub fn install(it: &mut Interp, ns: &Gc) {
    let (ctor, proto) = make_service(it, ns, "Collator", 0, construct);
    install_supported_locales(it, &ctor);
    it.def_method(&proto, "resolvedOptions", 0, resolved_options);
    install_compare_getter(it, &proto);
}

fn install_compare_getter(it: &mut Interp, proto: &Gc) {
    let g = it.make_native("get compare", 0, |i, this, _| {
        let o = brand_slot(i, &this, "__co")?;
        if let Some(f) = o.borrow().props.get("__co_bound").map(|p| p.value()) {
            return Ok(f);
        }
        let f = i.make_native("", 2, |i, that, a| {
            compare(i, &that, &arg(a, 0), &arg(a, 1))
        });
        let bound = crate::intl::numberformat::bind_this(i, Value::Obj(f), this.clone());
        set_builtin(&o, "__co_bound", bound.clone());
        Ok(bound)
    });
    proto.borrow_mut().props.insert(
        "compare",
        crate::value::Property::accessor_prop(Some(Value::Obj(g)), None, false, true),
    );
}

fn construct(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    // Legacy service: callable without `new` (returns a fresh instance either way).
    let requested = canonicalize_locale_list(i, &arg(a, 0))?;
    let options = coerce_options(i, &arg(a, 1))?;
    let usage = get_option(i, &options, "usage", &["sort", "search"], Some("sort"))?.unwrap();
    read_locale_matcher(i, &options)?;
    let collation_opt = get_option(i, &options, "collation", &[], None)?;
    let numeric = {
        let v = ab(i.get_member(&options, "numeric"))?;
        if matches!(v, Value::Undefined) {
            None
        } else {
            Some(i.to_boolean(&v))
        }
    };
    let case_first = get_option(i, &options, "caseFirst", &["upper", "lower", "false"], None)?;
    let sensitivity = get_option(
        i,
        &options,
        "sensitivity",
        &["base", "accent", "case", "variant"],
        Some("variant"),
    )?
    .unwrap();
    let ignore_punct_opt = {
        let v = ab(i.get_member(&options, "ignorePunctuation"))?;
        if matches!(v, Value::Undefined) {
            None
        } else {
            Some(i.to_boolean(&v))
        }
    };
    let resolved = resolve_locale(i, &requested, &["co", "kn", "kf"]);
    // ignorePunctuation defaults per locale: the dictionary-ordered locales (Thai) default to true.
    let ignore_punct =
        ignore_punct_opt.unwrap_or_else(|| resolved.locale.split('-').next() == Some("th"));
    let kw = |k: &str| {
        resolved
            .keywords
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| v.clone())
    };
    let numeric_opt = numeric;
    let case_first_opt = case_first.clone();
    // The option wins over the locale's -u- keyword; a bare -u-kn (empty value) means numeric=true.
    let numeric = numeric_opt.unwrap_or_else(|| match kw("kn") {
        Some(v) => v != "false",
        None => false,
    });
    let case_first = case_first_opt
        .clone()
        .or_else(|| kw("kf"))
        .unwrap_or_else(|| "false".to_string());
    // The `-u-co-` value must be a known collation type (never the reserved standard/search); an
    // unknown one falls back to "default".
    const COLLATIONS: [&str; 15] = [
        "compat", "dict", "emoji", "eor", "phonebk", "phonetic", "pinyin", "reformed", "searchjl",
        "stroke", "trad", "unihan", "zhuyin", "big5han", "gb2312",
    ];
    // A collation is *supported* per locale (phonebk for German; eor broadly). The `collation`
    // option overrides the -u-co extension when supported; an unsupported value is ignored.
    let res_lang = resolved
        .locale
        .split('-')
        .next()
        .unwrap_or("en")
        .to_string();
    let supported = |c: &str| supported_collation(&res_lang, c);
    let opt_co = collation_opt
        .filter(|c| COLLATIONS.contains(&c.as_str()) && supported(c))
        .filter(|_| usage == "sort");
    let ext_co = kw("co").filter(|c| COLLATIONS.contains(&c.as_str()) && supported(c));
    let collation = opt_co
        .clone()
        .or_else(|| ext_co.clone())
        .unwrap_or_else(|| "default".to_string());

    // ResolveLocale: reflect the surviving `-u-` keywords in the resolved locale string. A keyword
    // survives when its value came from the locale extension and no differing option overrode it
    // (keys are emitted in alphabetical order: co, kf, kn).
    let mut additions: Vec<(&str, String)> = Vec::new();
    if let Some(co) = ext_co {
        if opt_co.as_ref().is_none_or(|o| *o == co) {
            additions.push(("co", co));
        }
    }
    if let Some(kf) = kw("kf") {
        if ["upper", "lower", "false"].contains(&kf.as_str())
            && case_first_opt.as_deref().is_none_or(|o| o == kf)
        {
            additions.push(("kf", kf));
        }
    }
    if let Some(kn) = kw("kn") {
        let kn_bool = kn != "false";
        if numeric_opt.is_none_or(|o| o == kn_bool) {
            // Canonical form: the `true` value is elided (`-u-kn`), `false` is spelled out.
            additions.push((
                "kn",
                if kn_bool {
                    String::new()
                } else {
                    "false".to_string()
                },
            ));
        }
    }
    let locale = if additions.is_empty() {
        resolved.locale.clone()
    } else {
        let ext: String = additions
            .iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    format!("-{k}")
                } else {
                    format!("-{k}-{v}")
                }
            })
            .collect();
        format!("{}-u{}", resolved.locale, ext)
    };

    let obj = i.new_object();
    if let Some(proto) = instance_proto(i, "Intl.Collator")? {
        obj.borrow_mut().set_proto(Some(proto));
    }
    set_builtin(&obj, "__co", Value::Bool(true));
    set_builtin(&obj, "__co_locale", Value::from_string(locale));
    set_builtin(&obj, "__co_usage", Value::from_string(usage));
    set_builtin(&obj, "__co_sensitivity", Value::from_string(sensitivity));
    set_builtin(&obj, "__co_ignorepunct", Value::Bool(ignore_punct));
    set_builtin(&obj, "__co_numeric", Value::Bool(numeric));
    set_builtin(&obj, "__co_collation", Value::from_string(collation));
    set_builtin(&obj, "__co_casefirst", Value::from_string(case_first));
    Ok(Value::Obj(obj))
}

fn compare(i: &mut Interp, this: &Value, a: &Value, b: &Value) -> Result<Value, Value> {
    let o = brand_slot(i, this, "__co")?;
    let get = |k: &str| match o.borrow().props.get(k).map(|p| p.value()) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    };
    let getb = |k: &str| {
        matches!(
            o.borrow().props.get(k).map(|p| p.value()),
            Some(Value::Bool(true))
        )
    };
    let sa = ab(i.to_string(a))?.to_string();
    let sb = ab(i.to_string(b))?.to_string();
    let sensitivity = get("__co_sensitivity");
    let options = Options {
        marks: matches!(sensitivity.as_str(), "accent" | "variant"),
        case: matches!(sensitivity.as_str(), "case" | "variant"),
        numeric: getb("__co_numeric"),
        ignore_punctuation: getb("__co_ignorepunct"),
        upper_first: get("__co_casefirst") == "upper",
        // German ä/ö/ü expand to ae/oe/ue under the phonebook collation and in search usage.
        expand_umlaut: {
            let lang = get("__co_locale");
            let lang = lang.split('-').next().unwrap_or("");
            lang == "de" && (get("__co_collation") == "phonebk" || get("__co_usage") == "search")
        },
    };
    Ok(Value::Num(f64::from(collate::compare(&sa, &sb, &options) as i8)))
}

fn resolved_options(i: &mut Interp, this: Value, _a: &[Value]) -> Result<Value, Value> {
    let o = brand_slot(i, &this, "__co")?;
    let get = |k: &str| {
        o.borrow()
            .props
            .get(k)
            .map(|p| p.value())
            .unwrap_or(Value::Undefined)
    };
    let res = i.new_object();
    set_data(&res, "locale", get("__co_locale"));
    set_data(&res, "usage", get("__co_usage"));
    set_data(&res, "sensitivity", get("__co_sensitivity"));
    set_data(&res, "ignorePunctuation", get("__co_ignorepunct"));
    set_data(&res, "collation", get("__co_collation"));
    set_data(&res, "numeric", get("__co_numeric"));
    set_data(&res, "caseFirst", get("__co_casefirst"));
    Ok(Value::Obj(res))
}

/// Whether a locale's Collator supports a collation type (mirrors the CLDR availability that
/// Intl.supportedValuesOf("collation") reflects). "eor"/"emoji" are available everywhere.
pub(super) fn supported_collation(lang: &str, c: &str) -> bool {
    match c {
        "eor" | "emoji" => true,
        "phonebk" => lang == "de",
        "compat" => lang == "ar",
        "trad" => lang == "es",
        "dict" => lang == "si",
        "phonetic" => lang == "ln",
        "reformed" => lang == "sv",
        "searchjl" => lang == "ko",
        "pinyin" | "stroke" | "zhuyin" | "big5han" | "gb2312" | "unihan" => lang == "zh",
        _ => false,
    }
}
