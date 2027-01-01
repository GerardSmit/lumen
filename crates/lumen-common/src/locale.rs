//! Shared, CLDR-derived symbols for explicitly named locales.

/// The (decimal, group) separators for a locale's `latn` number symbols, and the grouping sizes
/// (primary, secondary) — e.g. Indian `en-IN` groups as 3;2.
pub fn number_symbols(lang: &str, region: &str) -> (&'static str, &'static str, (usize, usize)) {
    // (decimal, group, (primary_group, secondary_group))
    match (lang, region) {
        ("en", "IN") | ("hi", _) | ("bn", "IN") | ("ta", "IN") => (".", ",", (3, 2)),
        ("de", _) | ("es", "ES") | ("it", _) | ("nl", _) | ("da", _) | ("id", _) | ("tr", _) => {
            (",", ".", (3, 3))
        }
        // European Portuguese groups with a no-break space; Brazilian uses ".".
        ("pt", "PT") => (",", "\u{00a0}", (3, 3)),
        // Polish groups with a plain no-break space (U+00A0) and applies minimumGroupingDigits=2.
        ("pl", _) => (",", "\u{00a0}", (3, 3)),
        ("fr", _) | ("ru", _) | ("cs", _) | ("hu", _) | ("fi", _) | ("sv", _) => {
            (",", "\u{202f}", (3, 3))
        }
        ("es", _) => (",", ".", (3, 3)),
        ("pt", _) => (",", ".", (3, 3)),
        // English, Japanese, Chinese, Korean, and the default: "." decimal, "," group, 3;3.
        _ => (".", ",", (3, 3)),
    }
}

/// CLDR weekday names for the locale keys shipped with the month data.
/// Sunday is zero. A short label on its own can differ from a weekday
/// in a date, as in German "Mo" and "Mo.". Fall back to English.
pub fn weekday_name(locale: &str, day: u8, width: &str, with_day: bool) -> Option<&'static str> {
    let names: &[&str; 7] = match (locale, width, with_day) {
        ("ar", "narrow", _) => &["ح", "ن", "ث", "ر", "خ", "ج", "س"],
        ("ar", "short", _) | ("ar", "long", _) => &["الأحد", "الاثنين", "الثلاثاء", "الأربعاء", "الخميس", "الجمعة", "السبت"],
        ("de", "narrow", _) => &["S", "M", "D", "M", "D", "F", "S"],
        ("de", "short", false) => &["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"],
        ("de", "short", true) => &["So.", "Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa."],
        ("de", "long", _) => &["Sonntag", "Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag"],
        ("es", "narrow", _) => &["D", "L", "M", "X", "J", "V", "S"],
        ("es", "short", _) => &["dom", "lun", "mar", "mié", "jue", "vie", "sáb"],
        ("es", "long", _) => &["domingo", "lunes", "martes", "miércoles", "jueves", "viernes", "sábado"],
        ("fr", "narrow", _) => &["D", "L", "M", "M", "J", "V", "S"],
        ("fr", "short", _) => &["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
        ("fr", "long", _) => &["dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi"],
        ("it", "narrow", _) => &["D", "L", "M", "M", "G", "V", "S"],
        ("it", "short", _) => &["dom", "lun", "mar", "mer", "gio", "ven", "sab"],
        ("it", "long", _) => &["domenica", "lunedì", "martedì", "mercoledì", "giovedì", "venerdì", "sabato"],
        ("ja", "narrow", _) | ("ja", "short", _) => &["日", "月", "火", "水", "木", "金", "土"],
        ("ja", "long", _) => &["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"],
        ("ko", "narrow", _) | ("ko", "short", _) => &["일", "월", "화", "수", "목", "금", "토"],
        ("ko", "long", _) => &["일요일", "월요일", "화요일", "수요일", "목요일", "금요일", "토요일"],
        ("nl", "narrow", _) => &["Z", "M", "D", "W", "D", "V", "Z"],
        ("nl", "short", _) => &["zo", "ma", "di", "wo", "do", "vr", "za"],
        ("nl", "long", _) => &["zondag", "maandag", "dinsdag", "woensdag", "donderdag", "vrijdag", "zaterdag"],
        ("pt", "narrow", _) => &["D", "S", "T", "Q", "Q", "S", "S"],
        ("pt", "short", _) => &["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."],
        ("pt", "long", _) => &["domingo", "segunda-feira", "terça-feira", "quarta-feira", "quinta-feira", "sexta-feira", "sábado"],
        ("ru", "narrow", _) => &["В", "П", "В", "С", "Ч", "П", "С"],
        ("ru", "short", _) => &["вс", "пн", "вт", "ср", "чт", "пт", "сб"],
        ("ru", "long", _) => &["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"],
        ("zh-Hans", "narrow", _) | ("zh-Hant", "narrow", _) => &["日", "一", "二", "三", "四", "五", "六"],
        ("zh-Hans", "short", _) => &["周日", "周一", "周二", "周三", "周四", "周五", "周六"],
        ("zh-Hans", "long", _) | ("zh-Hant", "long", _) => &["星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"],
        ("zh-Hant", "short", _) => &["週日", "週一", "週二", "週三", "週四", "週五", "週六"],
        _ => {
            let name = *crate::civil::DAY_NAMES.get(day as usize)?;
            return match width {
                "long" => Some(name),
                "short" => Some(&name[..3]),
                "narrow" => Some(&name[..1]),
                _ => None,
            };
        }
    };
    names.get(day as usize).copied()
}

/// Display order of the calendar fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DateField {
    Day,
    Month,
    Year,
}

/// Field order and the literals between day and month, and between
/// the year and the rest of the date. For a numeric date both literals
/// are the same. A named month uses the locale's written date pattern.
pub fn date_pattern(
    lang: &str,
    month_name: Option<&str>,
    with_day: bool,
) -> ([DateField; 3], &'static str, &'static str) {
    use DateField::*;
    let dmy = [Day, Month, Year];
    let mdy = [Month, Day, Year];
    let ymd = [Year, Month, Day];
    if let Some(width) = month_name {
        return match (lang, width) {
            ("de", _) => (dmy, ". ", " "),
            ("es", "long") | ("pt", _) => (dmy, " de ", " de "),
            ("fr" | "nl" | "it" | "es" | "ru" | "ar", _) => (dmy, " ", " "),
            ("ja" | "zh", _) => (ymd, "", "年"),
            ("ko", _) => (ymd, " ", "년 "),
            _ => (mdy, " ", if with_day { ", " } else { " " }),
        };
    }
    let (fields, sep) = match lang {
        "de" if !with_day => (dmy, "/"),
        "ar" => (dmy, "\u{200f}/"),
        "de" | "ru" | "fi" | "cs" | "sk" | "uk" | "bg" | "sr" | "lv" | "et" | "ro"
        | "no" | "nb" | "da" | "is" | "mk" | "sq" | "hr" | "pl" | "sl" => (dmy, "."),
        "fr" | "es" | "it" | "pt" | "el" | "id" | "ms" | "vi" | "he" | "th"
        | "ca" | "gl" | "uz" => (dmy, "/"),
        "nl" | "sw" => (dmy, "-"),
        "hu" | "ko" => (ymd, ". "),
        "lt" | "sv" => (ymd, "-"),
        "ja" | "zh" | "eu" => (ymd, "/"),
        _ => (mdy, "/"),
    };
    (fields, sep, sep)
}

/// Position of a weekday relative to the other calendar fields and
/// the literals surrounding it. A standalone label has no punctuation.
pub enum WeekdayPosition {
    First(&'static str),
    Last(&'static str, &'static str),
}

pub fn weekday_position(
    locale: &str,
    width: &str,
    month_name: Option<&str>,
    with_day: bool,
) -> WeekdayPosition {
    use WeekdayPosition::*;
    if !with_day {
        return Last(" ", "");
    }
    match locale {
        "fr" | "it" | "nl" => First(" "),
        "ar" => First("، "),
        "ja" if width != "long" => Last("(", ")"),
        "zh-Hant" if month_name.is_none() => Last("（", "）"),
        "ja" | "zh-Hans" | "zh-Hant" => Last("", ""),
        "ko" if width == "long" || month_name == Some("long") => Last(" ", ""),
        "ko" => Last(" (", ")"),
        _ => First(", "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays_use_the_date_context_and_width() {
        for day in 0..7 {
            let word = weekday_name("de", day, "short", false).unwrap();
            assert_eq!(weekday_name("de", day, "short", true).unwrap(), format!("{word}."));
            assert_eq!(weekday_name("en", day, "short", false), weekday_name("en", day, "short", true));
        }
        assert_eq!(weekday_name("de", 3, "long", true), Some("Mittwoch"));
        assert_eq!(weekday_name("fr", 4, "short", false), Some("jeu."));
        assert_eq!(weekday_name("ja", 1, "narrow", true), Some("月"));
        assert_eq!(weekday_name("en", 7, "long", true), None);
        assert_eq!(weekday_name("de", 2, "unknown", true), None);
    }
}
