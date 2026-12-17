//! Host globalization switches are resolved per runtime. Give each program
//! a private runtimeconfig and leave the shared SDK build cache untouched.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn run(src: &str, settings: &str) -> Option<String> {
    let dll = dotnet::build("cil-runtime-globalization", src)?;
    let original = std::fs::read_to_string(dll.with_extension("runtimeconfig.json")).unwrap();
    let config = lumen_common::json::parse(&original).unwrap();
    let version = config.get("runtimeOptions").unwrap().get("framework").unwrap().get("version").unwrap().as_str().unwrap();
    let base = dll.parent().unwrap().join(format!("config-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let copy = base.join("app.dll");
    std::fs::copy(&dll, &copy).unwrap();
    let doc = r#"{"runtimeOptions":{"framework":{"name":"Microsoft.NETCore.App","version":"VERSION"},"configProperties":{SETTINGS}}}"#
        .replace("VERSION", version).replace("SETTINGS", settings);
    std::fs::write(copy.with_extension("runtimeconfig.json"), doc).unwrap();
    let result = dotnet::run(&copy, Some("off"), Duration::from_secs(30));
    assert_eq!(result.code, 0, "{}\n{}", result.stdout, result.stderr);
    Some(result.stdout.trim().to_owned())
}

#[cfg(not(any(feature = "gc-embedded", target_os = "none", target_arch = "wasm32")))]
#[test]
fn desktop_numeric_cultures_supply_real_conventions_to_managed_formatters() {
    let _ = run(r#"
using System;
using System.Globalization;
using System.Numerics;

class Program
{
    static int Main()
    {
        var us = CultureInfo.GetCultureInfo("en-US");
        if (us.Name != "en-US" || us.NumberFormat.CurrencySymbol != "$") return 1;
        if (new Vector3(1, 2, 3).ToString("C2", us) != "<$1.00, $2.00, $3.00>") return 2;
        if (12345.5.ToString("N2", new CultureInfo("nl-NL")) != "12.345,50") return 3;
        if (12345.5.ToString("N2", new CultureInfo("fr-FR")) != "12\u202f345,50") return 4;
        if (1234567.ToString("N0", new CultureInfo("en-IN")) != "12,34,567") return 5;
        if (CultureInfo.InvariantCulture.NumberFormat.CurrencySymbol != "\u00a4") return 6;
        return 0;
    }
}
"#, "");
}

#[test]
fn explicit_invariant_and_predefined_only_modes_are_respected() {
    let _ = run(r#"
using System;
using System.Globalization;
class Program
{
    static int Main()
    {
        try { _ = new CultureInfo("en-US"); return 1; }
        catch (CultureNotFoundException) { return 0; }
    }
}
"#, r#""System.Globalization.Invariant":true"#);

    let _ = run(r#"
using System.Globalization;
class Program
{
    static int Main()
    {
        var named = new CultureInfo("nl-NL");
        return named.Name == "nl-NL" && named.NumberFormat.NumberDecimalSeparator == "." &&
            named.NumberFormat.CurrencySymbol == "\u00a4" ? 0 : 1;
    }
}
"#, r#""System.Globalization.Invariant":true,"System.Globalization.PredefinedCulturesOnly":false"#);
}

#[test]
fn date_time_now_has_local_kind_and_the_host_offset() {
    let Some(output) = run(r#"
using System;
class Program
{
    static int Main()
    {
        DateTime utc = DateTime.UtcNow;
        DateTime local = DateTime.Now;
        if (utc.Kind != DateTimeKind.Utc || local.Kind != DateTimeKind.Local) return 1;
        long diff = local.Ticks - utc.Ticks;
        if (diff < -TimeSpan.TicksPerDay || diff > TimeSpan.TicksPerDay) return 2;
        Console.WriteLine(utc.Ticks);
        Console.WriteLine(diff);
        return 0;
    }
}
"#, "") else { return };
    let mut fields = output.lines().map(|s| s.parse::<i64>().unwrap());
    let utc = fields.next().unwrap();
    let elapsed = fields.next().unwrap();
    const SECOND: i64 = 10_000_000;
    let offset = ((elapsed as f64 / (60 * SECOND) as f64).round() as i64) * 60;
    assert!((elapsed - offset * SECOND).abs() < 5 * SECOND);
    let unix = (utc - 621_355_968_000_000_000) / SECOND;
    assert!(unix > 0);
    #[cfg(all(unix, not(feature = "gc-embedded")))]
    assert_eq!(offset, lumen_os::time::localtime(unix).unwrap().gmtoff);
    #[cfg(feature = "gc-embedded")]
    assert_eq!(offset, 0);
}

#[test]
fn invariant_zone_and_random_uuid_bits() {
    let _ = run(r#"
using System;
class Program
{
    static unsafe int Main()
    {
        long before = DateTime.UtcNow.Ticks;
        long now = DateTime.Now.Ticks;
        long after = DateTime.UtcNow.Ticks;
        if (now < before || now > after) return 1;
        Guid a = Guid.NewGuid(), b = Guid.NewGuid();
        if (a == b || a == Guid.Empty || b == Guid.Empty) return 2;
        byte* bytes = (byte*)&a;
        if ((bytes[7] & 0xf0) != 0x40 || (bytes[8] & 0xc0) != 0x80) return 3;
        return 0;
    }
}
"#, r#""System.TimeZoneInfo.Invariant":true"#);
}
