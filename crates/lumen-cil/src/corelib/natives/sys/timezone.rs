//! CoreLib represents DateTime as a count of 100 ns ticks and two kind bits.
//! Let DateTime.Now set those bits itself. The host supplies the offset for
//! the exact UTC instant and identifies the daylight side of a repeated hour.

use super::*;

const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
const SECOND: i64 = 10_000_000;
const MAX_TICKS: i64 = 3_155_378_975_999_999_999;
const TICKS_MASK: i64 = (1i64 << 62) - 1;

#[cfg(unix)]
fn local(sec: i64) -> (i64, bool) {
    if let Ok(tm) = lumen_os::time::localtime(sec) {
        return (tm.gmtoff, tm.isdst > 0);
    }
    let offset = lumen_os::time::system_zone().and_then(|name| lumen_common::tz::offset_at(&name, sec));
    (i64::from(offset.unwrap_or(0)), false)
}

#[cfg(not(any(windows, unix)))]
fn local(sec: i64) -> (i64, bool) {
    let offset = lumen_common::local_tz::local_zone_index()
        .map_or(0, |zone| lumen_common::local_tz::zone_offset_sec(zone, sec));
    (i64::from(offset), false)
}

#[cfg(windows)]
fn local(sec: i64) -> (i64, bool) {
    windows::local(sec)
}

fn ticks_at(utc: i64, lookup: impl Fn(i64) -> (i64, bool)) -> (i64, bool) {
    let sec = (utc - UNIX_EPOCH_TICKS).div_euclid(SECOND);
    let (offset, daylight) = lookup(sec);
    // Compare the wall time against a candidate on the other side of a
    // nearby transition. Neither the order nor a one-hour delta is assumed.
    let ambiguous = daylight && [-86_400, 86_400].into_iter().any(|delta| {
        let (other, dst) = lookup(sec + delta);
        if dst || other == offset {
            return false;
        }
        let candidate = sec + offset - other;
        lookup(candidate) == (other, false)
    });
    ((utc + offset * SECOND).clamp(0, MAX_TICKS), ambiguous)
}

#[lumen_bind::module(name = "local_time")]
pub mod clock {
    use super::*;

    #[op(rename(cil = "override System.TimeZoneInfo::GetLocalDateTimeNowTicks/2"))]
    pub fn local_ticks(rt: &mut CilCtx, utc: Addr, ambiguous: Addr) -> Result<i64, Value> {
        if utc.0 == 0 || ambiguous.0 == 0 {
            return rt.null_ref();
        }
        // SAFETY: the managed arguments are a DateTime value and an out bool.
        let ticks = unsafe { mem::read::<i64>(utc.0) } & TICKS_MASK;
        let (ticks, repeated) = if rt.globalization.invariant_time { (ticks, false) } else { ticks_at(ticks, local) };
        unsafe { mem::write::<u8>(ambiguous.0, u8::from(repeated)) };
        Ok(ticks)
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use lumen_common::civil::{days_from_civil, Tm};

    type SystemTime = [u16; 8];

    // Interop.Kernel32.TIME_DYNAMIC_ZONE_INFORMATION has the same first
    // 172 bytes as TIME_ZONE_INFORMATION. The key and flag follow them.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Zone {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
        key: [u16; 128],
        disabled: u8,
        padding: [u8; 3],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDynamicTimeZoneInformation(zone: *mut Zone) -> u32;
        fn SystemTimeToTzSpecificLocalTimeEx(zone: *const Zone, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }

    fn current() -> Option<(u32, Zone)> {
        // SAFETY: Zone consists only of integers. The API initializes a
        // complete DYNAMIC_TIME_ZONE_INFORMATION on success.
        let mut zone: Zone = unsafe { std::mem::zeroed() };
        let status = unsafe { GetDynamicTimeZoneInformation(&mut zone) };
        (status != u32::MAX).then_some((status, zone))
    }

    pub(super) fn local(sec: i64) -> (i64, bool) {
        let Some((status, zone)) = current() else { return (0, false) };
        let tm = Tm::from_epoch(sec, 0);
        let utc = [tm.year as u16, tm.mon as u16, 0, tm.mday as u16, tm.hour as u16, tm.min as u16, tm.sec as u16, 0];
        let mut result = [0u16; 8];
        let standard = -60 * (i64::from(zone.bias) + i64::from(zone.standard_bias));
        let daylight = -60 * (i64::from(zone.bias) + i64::from(zone.daylight_bias));
        // SAFETY: all three pointers remain live and have their Win32 layout.
        let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(&zone, &utc, &mut result) };
        if ok == 0 {
            return if status == 2 { (daylight, true) } else { (standard, false) };
        }
        let [year, month, _, day, hour, minute, second, _] = result.map(i64::from);
        let wall = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
        let offset = wall - sec;
        (offset, zone.disabled == 0 && offset != standard && offset == daylight)
    }

    #[lumen_bind::module(name = "windows_time_zone")]
    pub mod zone {
        use super::*;

        #[op(rename(cil = "kernel32!GetDynamicTimeZoneInformation"))]
        pub fn dynamic(data: Addr) -> u32 {
            if data.0 == 0 {
                return u32::MAX;
            }
            let Some((status, zone)) = current() else { return u32::MAX };
            // SAFETY: the caller passes one writable dynamic time-zone struct.
            unsafe { mem::write(data.0, zone) };
            status
        }

        // Use the managed Win32 rule constructor directly. Registry APIs are
        // not part of the Lumen PAL, but Windows already returned those rules.
        #[op(rename(cil = "override System.TimeZoneInfo::GetLocalTimeZone/1"))]
        pub fn zone_info(rt: &mut CilCtx, _cache: Value) -> Result<Value, Value> {
            let zone = if rt.globalization.invariant_time { None } else { current() };
            let Some((_, mut zone)) = zone else {
                let m = rt.corelib_method("System.TimeZoneInfo", "get_Utc", 0)?;
                let f = rt.method_value(m);
                return rt.call_func(f, &[]);
            };
            let m = rt.corelib_method("System.TimeZoneInfo", "GetLocalTimeZoneFromWin32Data", 2)?;
            let f = rt.method_value(m);
            let dst_disabled = i32::from(zone.disabled != 0);
            let ptr = std::ptr::addr_of_mut!(zone) as usize;
            rt.call_func(f, &[Value::Ptr(ptr), Value::i4(dst_disabled)])
        }
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<clock::Module>(table);
    #[cfg(windows)]
    crate::bind::install::<windows::zone::Module>(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_ticks_preserve_subsecond_ticks_and_mark_only_the_daylight_fold() {
        let switch = |s| if s < 0 { (39_600, true) } else { (37_800, false) };
        let utc = UNIX_EPOCH_TICKS - 600 * SECOND + 123;
        let (early, ambiguous) = ticks_at(utc, switch);
        assert!(ambiguous);
        assert_eq!(early, utc + 39_600 * SECOND);
        assert_eq!(ticks_at(utc + 1800 * SECOND, switch), (early, false));
        assert!(!ticks_at(utc - 1800 * SECOND, switch).1);
        assert_eq!(ticks_at(0, |_| (-3600, false)), (0, false));
        assert_eq!(ticks_at(MAX_TICKS, |_| (3600, false)), (MAX_TICKS, false));
    }
}
