//! Host civil time for guest libc. No host pointers cross the guest ABI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalStamp {
    /// sec, min, hour, mday, mon (Jan = 0), year since 1900, wday, yday, isdst
    pub parts: [i32; 9],
    /// Local minus UTC, in seconds.
    pub offset: i64,
    pub zone: String,
}

pub use platform::{local_at, local_mktime};

#[cfg(unix)]
mod platform {
    use super::LocalStamp;
    use std::ffi::CStr;

    fn stamp(tm: &libc::tm) -> LocalStamp {
        let zone = if tm.tm_zone.is_null() {
            String::new()
        } else {
            // localtime_r returns a C-library-owned NUL-terminated name.
            unsafe { CStr::from_ptr(tm.tm_zone) }
                .to_string_lossy()
                .into_owned()
        };
        LocalStamp {
            parts: [
                tm.tm_sec,
                tm.tm_min,
                tm.tm_hour,
                tm.tm_mday,
                tm.tm_mon,
                tm.tm_year,
                tm.tm_wday,
                tm.tm_yday,
                tm.tm_isdst,
            ],
            offset: tm.tm_gmtoff as i64,
            zone,
        }
    }

    pub fn local_at(seconds: i64) -> Option<LocalStamp> {
        let t: libc::time_t = seconds.try_into().ok()?;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return None;
        }
        Some(stamp(&tm))
    }

    pub fn local_mktime(p: [i32; 9]) -> Option<(i64, LocalStamp)> {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_sec = p[0];
        tm.tm_min = p[1];
        tm.tm_hour = p[2];
        tm.tm_mday = p[3];
        tm.tm_mon = p[4];
        tm.tm_year = p[5];
        tm.tm_wday = -1;
        tm.tm_isdst = p[8];
        let t = unsafe { libc::mktime(&mut tm) } as i64;
        let result = local_at(t)?;
        // -1 is both a valid Unix instant and the failure sentinel.
        if t == -1
            && [
                tm.tm_sec, tm.tm_min, tm.tm_hour, tm.tm_mday, tm.tm_mon, tm.tm_year, tm.tm_wday,
            ] != result.parts[..7]
        {
            return None;
        }
        Some((t, result))
    }
}

#[cfg(windows)]
mod platform {
    use super::LocalStamp;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Tzi {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SystemTime) -> i32;
        fn SystemTimeToFileTime(st: *const SystemTime, ft: *mut FileTime) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            tzi: *const c_void,
            utc: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
        fn TzSpecificLocalTimeToSystemTimeEx(
            tzi: *const c_void,
            local: *const SystemTime,
            utc: *mut SystemTime,
        ) -> i32;
        fn GetTimeZoneInformationForYear(year: u16, dynamic: *mut c_void, tzi: *mut Tzi) -> i32;
    }

    const UNIX_DELTA: i64 = 11_644_473_600;
    const HZ: i64 = 10_000_000;
    fn civil(sec: i64) -> Option<SystemTime> {
        let n = sec.checked_add(UNIX_DELTA)?.checked_mul(HZ)?;
        if n < 0 {
            return None;
        }
        let ft = FileTime {
            low: n as u32,
            high: (n >> 32) as u32,
        };
        let mut st = SystemTime::default();
        (unsafe { FileTimeToSystemTime(&ft, &mut st) } != 0).then_some(st)
    }
    fn scalar(st: &SystemTime) -> Option<i64> {
        let mut ft = FileTime::default();
        if unsafe { SystemTimeToFileTime(st, &mut ft) } == 0 {
            return None;
        }
        let n = (u64::from(ft.high) << 32) | u64::from(ft.low);
        Some(i64::try_from(n).ok()? / HZ - UNIX_DELTA)
    }
    fn zone(year: u16) -> Option<Tzi> {
        let mut info = Tzi::default();
        // Win32 specifies the *local* year. NULL selects the active Windows zone.
        (unsafe { GetTimeZoneInformationForYear(year, null_mut(), &mut info) } != 0).then_some(info)
    }
    impl Tzi {
        fn has_dst(&self) -> bool {
            self.daylight_date.month != 0 && self.standard_date.month != 0
        }
        fn bias_sec(&self, daylight: bool) -> i64 {
            let extra = if !self.has_dst() {
                0
            } else if daylight {
                self.daylight_bias
            } else {
                self.standard_bias
            };
            (i64::from(self.bias) + i64::from(extra)) * 60
        }
    }

    pub fn local_at(seconds: i64) -> Option<LocalStamp> {
        let utc = civil(seconds)?;
        let mut l = SystemTime::default();
        if unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut l) } == 0 {
            return None;
        }
        let tzi = zone(l.year)?;
        let wall = scalar(&l)?;
        let offset = wall - seconds;
        let dst = tzi.has_dst()
            && tzi.bias_sec(true) != tzi.bias_sec(false)
            && offset == -tzi.bias_sec(true);
        let name = if dst {
            &tzi.daylight_name
        } else {
            &tzi.standard_name
        };
        let zone = String::from_utf16_lossy(
            &name[..name.iter().position(|&w| w == 0).unwrap_or(name.len())],
        );
        let jan1 = SystemTime {
            year: l.year,
            month: 1,
            day: 1,
            ..SystemTime::default()
        };
        let yday = ((wall - scalar(&jan1)?) / 86_400) as i32;
        Some(LocalStamp {
            parts: [
                l.second.into(),
                l.minute.into(),
                l.hour.into(),
                l.day.into(),
                i32::from(l.month) - 1,
                i32::from(l.year) - 1900,
                l.weekday.into(),
                yday,
                i32::from(dst),
            ],
            offset,
            zone,
        })
    }

    pub fn local_mktime(p: [i32; 9]) -> Option<(i64, LocalStamp)> {
        // Normalize the civil fields before consulting DST (month 12, day 0,
        // hour 24, etc. are valid mktime inputs). This is civil arithmetic, not
        // a real elapsed-time addition through a daylight-saving transition.
        let year = i64::from(p[5]) + 1900 + i64::from(p[4]).div_euclid(12);
        let first = SystemTime {
            year: year.try_into().ok()?,
            month: (p[4].rem_euclid(12) + 1) as u16,
            day: 1,
            ..SystemTime::default()
        };
        let wall = scalar(&first)?
            + (i64::from(p[3]) - 1) * 86_400
            + i64::from(p[2]) * 3600
            + i64::from(p[1]) * 60
            + i64::from(p[0]);
        let l = civil(wall)?;
        let sec = if p[8] < 0 {
            let mut utc = SystemTime::default();
            if unsafe { TzSpecificLocalTimeToSystemTimeEx(std::ptr::null(), &l, &mut utc) } == 0 {
                return None;
            }
            scalar(&utc)?
        } else {
            // Respect the caller's explicit choice at an ambiguous autumn hour.
            wall + zone(l.year)?.bias_sec(p[8] > 0)
        };
        Some((sec, local_at(sec)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_calendar_round_trip_includes_pre_epoch_and_leap_dates() {
        for t in [-86400, -1, 0, 951_825_600, 1_704_110_400, 1_719_835_200] {
            let s = local_at(t).unwrap();
            let (back, rebuilt) = local_mktime(s.parts).unwrap();
            assert_eq!(back, t);
            assert_eq!(rebuilt, s);
            assert!((0..7).contains(&s.parts[6]));
            assert!((0..366).contains(&s.parts[7]));
            assert!(s.offset.abs() <= 24 * 3600);
        }
    }
    #[test]
    fn host_calendar_normalizes_guest_fields_before_applying_zone() {
        let t = 951_825_600;
        let s = local_at(t).unwrap();
        let mut p = s.parts;
        p[0] -= 60;
        p[1] += 1;
        p[5] -= 1;
        p[4] += 12;
        p[6] = -999;
        p[7] = -999;
        assert_eq!(local_mktime(p).unwrap(), (t, s));
    }
}
