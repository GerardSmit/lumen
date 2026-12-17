//! Named numeric cultures without an ICU dependency. CoreLib owns validation,
//! caching, NumberFormatInfo construction and all parsing and formatting.
//! Populate a fresh CultureData before it enters the managed culture cache.
//! Calendar and collation data continue to use CoreLib's invariant engine.

use super::*;
use crate::objects::{obj_of, store, text_of, write_field};
use crate::types::{Prim, Store};

type R<T> = Result<T, Value>;

const CULTURE_DATA: &str = "System.Globalization.CultureData";

fn default_region(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "en" => "US", "nl" => "NL", "de" => "DE", "fr" => "FR", "it" => "IT", "es" => "ES",
        "pt" => "BR", "ja" => "JP", "zh" => "CN", "ko" => "KR", "hi" => "IN", "ru" => "RU",
        "sv" => "SE", "pl" => "PL", "fi" => "FI", "da" => "DK", "tr" => "TR", "cs" => "CZ",
        _ => return None,
    })
}

struct Money {
    symbol: &'static str,
    iso: &'static str,
    digits: i32,
    positive: i32,
    negative: i32,
}

/// Pattern numbers follow NumberFormatInfo.Currency{Positive,Negative}Pattern.
fn money(lang: &str, region: &str) -> Option<Money> {
    let (symbol, iso, digits, positive, negative) = match region {
        "US" => ("$", "USD", 2, 0, 1),
        "GB" => ("£", "GBP", 2, 0, 1),
        "AU" => ("$", "AUD", 2, 0, 1),
        "NZ" => ("$", "NZD", 2, 0, 1),
        "CA" if lang == "fr" => ("$", "CAD", 2, 3, 8),
        "CA" => ("$", "CAD", 2, 0, 1),
        "MX" => ("$", "MXN", 2, 0, 1),
        "NL" | "BE" if lang == "nl" => ("€", "EUR", 2, 2, 12),
        "IE" | "MT" => ("€", "EUR", 2, 0, 1),
        "DE" | "FR" | "ES" | "IT" | "PT" | "BE" | "FI" | "GR" | "LU" | "SK" | "SI" | "HR" => ("€", "EUR", 2, 3, 8),
        "AT" => ("€", "EUR", 2, 2, 9),
        "JP" => ("￥", "JPY", 0, 0, 1),
        "CN" => ("¥", "CNY", 2, 0, 1),
        "TW" => ("$", "TWD", 2, 0, 1),
        "KR" => ("₩", "KRW", 0, 0, 1),
        "IN" => ("₹", "INR", 2, 0, 1),
        "BR" => ("R$", "BRL", 2, 2, 9),
        "RU" => ("₽", "RUB", 2, 3, 8),
        "SE" => ("kr", "SEK", 2, 3, 8),
        "DK" => ("kr.", "DKK", 2, 3, 8),
        "PL" => ("zł", "PLN", 2, 3, 8),
        "CZ" => ("Kč", "CZK", 2, 3, 8),
        "TR" => ("₺", "TRY", 2, 0, 1),
        "CH" => ("CHF", "CHF", 2, 2, 2),
        _ => return None,
    };
    Some(Money { symbol, iso, digits, positive, negative })
}

fn groups(rt: &mut CilCtx, main: usize, secondary: usize) -> R<Value> {
    let elem = rt.ts.prim_type(Prim::I4);
    let elem = rt.lift(elem)?;
    let len = if main == secondary { 1 } else { 2 };
    let arr = rt.new_array_of(elem, len)?;
    if let Some(o) = obj_of(&arr) {
        // SAFETY: this is a freshly allocated int[] with one or two entries.
        unsafe {
            store(o.body(), Store::I4, &Value::i4(main as i32));
            if len == 2 {
                store(o.body().add(4), Store::I4, &Value::i4(secondary as i32));
            }
        }
    }
    Ok(arr)
}

fn create(rt: &mut CilCtx, name: Value, overrides: i32) -> R<Value> {
    let Some(text) = text_of(&name) else { return Ok(Value::Null) };
    // These are the same limits and validation used by the managed
    // invariant CreateCultureData path, including resource name safety.
    if text.encode_utf16().count() > 85 || !rt.globalization.allow_named {
        return Ok(Value::Null);
    }
    let ty = rt.ts.known_type("System.Globalization.CultureInfo");
    let ty = rt.lift(ty)?;
    let verify = rt.ts.ty(ty).methods.iter().copied().find(|&m| {
        let md = rt.ts.method(m);
        md.name == "VerifyCultureName" && md.sig().params.len() == 2
            && matches!(md.sig().params.first(), Some(crate::metadata::SigType::String))
    });
    let Some(verify) = verify else { return rt.bad_program("missing culture name validator") };
    let f = rt.method_value(verify);
    if rt.call_func(f, &[name.clone(), Value::i4(0)])?.as_i4() != Some(1) {
        return Ok(Value::Null);
    }
    let normalize = rt.corelib_method(CULTURE_DATA, "NormalizeCultureName", 2)?;
    let f = rt.method_value(normalize);
    let mut neutral = 0u64;
    let normalized = rt.call_func(f, &[name, Value::Ptr(std::ptr::addr_of_mut!(neutral) as usize)])?;
    let neutral = neutral.to_ne_bytes()[0] != 0;
    let make = rt.corelib_method(CULTURE_DATA, "CreateCultureWithInvariantData", 0)?;
    let f = rt.method_value(make);
    let data = rt.call_func(f, &[])?;
    let Some(ty) = rt.type_of_value(&data) else { return rt.null_ref() };
    let aux = rt.ts.instance_field_auxes(ty);
    let aux = rt.lift(aux)?;
    let Value::Obj(ref g) = data else { return rt.null_ref() };
    let set = |key: &str, value: &Value| {
        // Field names, rather than offsets, allow the desktop CoreLib versions
        // to evolve independently. Optional fields retain managed defaults.
        if let Some(&field) = aux.get(key) {
            write_field(g, field, value);
        }
    };
    for key in ["_sName", "_sRealName", "_sWindowsName"] {
        set(key, &normalized);
    }
    set("_bNeutral", &Value::i4(i32::from(neutral)));
    set("_bUseOverridesUserSetting", &Value::i4(overrides));
    set("_iLanguage", &Value::i4(0x1000)); // LOCALE_CUSTOM_UNSPECIFIED
    if !rt.globalization.named_numbers {
        return Ok(data);
    }

    let Some(name) = text_of(&normalized) else { return rt.null_ref() };
    let mut parts = name.split(['-', '_']);
    let lang = parts.next().unwrap_or("");
    let region = parts.find(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic())).or_else(|| default_region(lang));
    let Some(region) = region else { return Ok(data) };
    let (decimal, group, (main, secondary)) = lumen_common::locale::number_symbols(lang, region);
    // The .NET data uses non-breaking spaces for these locales and apostrophe
    // grouping in Swiss German, which differ from the language-only fallback.
    let (decimal, group) = match (lang, region) {
        ("de", "CH") | ("it", "CH") => (".", "’"),
        ("fr", "CA") | ("sv" | "fi" | "cs" | "ru" | "hu", _) => (",", "\u{a0}"),
        ("es", "MX" | "US") => (".", ","),
        _ => (decimal, group),
    };
    let sizes = groups(rt, main, secondary)?;
    set("_waGrouping", &sizes);
    set("_waMonetaryGrouping", &sizes);
    let decimal_text = rt.new_string(decimal)?;
    let group_text = rt.new_string(group)?;
    set("_sDecimalSeparator", &decimal_text);
    set("_sMonetaryDecimal", &decimal_text);
    set("_sThousandSeparator", &group_text);
    set("_sMonetaryThousand", &group_text);
    set("_sListSeparator", &rt.new_string(if decimal == "," { ";" } else { "," })?);
    set("_sPositiveInfinity", &rt.new_string("∞")?);
    set("_sNegativeInfinity", &rt.new_string("-∞")?);
    set("_iDigits", &Value::i4(3));
    let percent = i32::from(!matches!(lang, "fr" | "de" | "es" | "sv" | "fi" | "cs" | "ru"));
    set("_iPositivePercent", &Value::i4(percent));
    set("_iNegativePercent", &Value::i4(percent));
    if let Some(money) = money(lang, region) {
        set("_sCurrency", &rt.new_string(money.symbol)?);
        set("_sIntlMonetarySymbol", &rt.new_string(money.iso)?);
        set("_iCurrencyDigits", &Value::i4(money.digits));
        set("_iCurrency", &Value::i4(money.positive));
        set("_iNegativeCurrency", &Value::i4(money.negative));
    }
    let language = rt.new_string(lang)?;
    let country = rt.new_string(region)?;
    set("_sISO639Language", &language);
    set("_sRegionName", &country);
    set("_sISO3166CountryName", &country);
    if !neutral {
        set("_sParent", &language);
        set("_sSpecificCulture", &normalized);
    } else {
        set("_sSpecificCulture", &rt.new_string(&format!("{lang}-{region}"))?);
    }
    Ok(data)
}

#[lumen_bind::module(name = "named_culture_data")]
pub mod cultures {
    use super::*;

    // Do not let an inherited DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=0 try
    // to bootstrap the native ICU loader in this managed-only host.
    #[op(rename(cil = "override System.Globalization.GlobalizationMode::get_Invariant()"))]
    pub fn invariant() -> bool {
        true
    }

    #[op(rename(cil = "override System.Globalization.GlobalizationMode::get_InvariantNoLoad()"))]
    pub fn invariant_no_load() -> bool {
        true
    }

    #[op(rename(cil = "override System.Globalization.GlobalizationMode::get_PredefinedCulturesOnly()"))]
    pub fn predefined_only(rt: &mut CilCtx) -> bool {
        !rt.globalization.allow_named
    }

    #[op(rename(cil = "override System.Globalization.CultureData::CreateCultureData/2"))]
    pub fn named(rt: &mut CilCtx, name: Value, user_override: i32) -> Result<Value, Value> {
        create(rt, name, user_override)
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<cultures::Module>(table);
}
