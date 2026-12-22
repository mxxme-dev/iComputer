//! Darwin arm64 calendar ABI: nine signed ints, four padding bytes, signed
//! long tm_gmtoff and a guest pointer to a NUL-terminated zone name.
use super::{stub_handler, GuestMemory, StubOutcome, StubRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use wineglass_host::calendar::{local_at, local_mktime, LocalStamp};

const TM: usize = 56;
const EFAULT: u32 = 14;
const ENOMEM: u32 = 12;
const EOVERFLOW: u32 = 84;

fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yo = y.rem_euclid(400);
    let mo = if m > 2 { m - 3 } else { m + 9 };
    era * 146097 + yo * 365 + yo / 4 - yo / 100 + (153 * mo + 2) / 5 + d - 1 - 719468
}

fn utc_at(stamp: i64) -> Option<LocalStamp> {
    let day = stamp.div_euclid(86400);
    let hms = stamp.rem_euclid(86400);
    let z = day + 719468;
    let era = z.div_euclid(146097);
    let dd = z.rem_euclid(146097);
    let yy = (dd - dd / 1460 + dd / 36524 - dd / 146096) / 365;
    let doy = dd - (365 * yy + yy / 4 - yy / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yy + era * 400 + i64::from(m <= 2);
    Some(LocalStamp {
        parts: [
            (hms % 60) as i32,
            (hms / 60 % 60) as i32,
            (hms / 3600) as i32,
            d as i32,
            (m - 1) as i32,
            i32::try_from(y - 1900).ok()?,
            (day + 4).rem_euclid(7) as i32,
            (day - days(y, 1, 1)) as i32,
            0,
        ],
        offset: 0,
        zone: "GMT".into(),
    })
}

fn utc_mktime(p: [i32; 9]) -> Option<(i64, LocalStamp)> {
    let mo = i64::from(p[4]);
    let year = i64::from(p[5]) + 1900 + mo.div_euclid(12);
    let day = days(year, mo.rem_euclid(12) + 1, i64::from(p[3]));
    let t = day
        .checked_mul(86400)?
        .checked_add(i64::from(p[2]) * 3600 + i64::from(p[1]) * 60 + i64::from(p[0]))?;
    Some((t, utc_at(t)?))
}

#[derive(Default)]
struct Arena {
    tm: Option<u64>,
    zones: HashMap<String, u64>,
}
impl Arena {
    fn put(
        &mut self,
        mem: &mut GuestMemory,
        dest: Option<u64>,
        t: &LocalStamp,
    ) -> Result<u64, u32> {
        let ptr = match dest {
            Some(ptr) if ptr != 0 && mem.is_mapped(ptr, TM as u64) => ptr,
            Some(_) => return Err(EFAULT),
            None => match self.tm.filter(|&p| mem.is_mapped(p, TM as u64)) {
                Some(p) => p,
                None => {
                    let p = mem.allocate_scratch(TM as u64).ok_or(ENOMEM)?;
                    self.tm = Some(p);
                    p
                }
            },
        };
        let name = t.zone.as_bytes();
        if name.len() > 4096 || name.contains(&0) {
            return Err(EOVERFLOW);
        }
        let n = (name.len() + 1) as u64;
        let z = match self
            .zones
            .get(&t.zone)
            .copied()
            .filter(|&p| mem.is_mapped(p, n))
        {
            Some(p) => p,
            None => {
                let p = mem.allocate_scratch(n).ok_or(ENOMEM)?;
                let mut bytes = Vec::with_capacity(n as usize);
                bytes.extend_from_slice(name);
                bytes.push(0);
                mem.write_bytes(p, &bytes).map_err(|_| EFAULT)?;
                self.zones.insert(t.zone.clone(), p);
                p
            }
        };
        let mut bytes = [0u8; TM];
        for (i, v) in t.parts.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        bytes[40..48].copy_from_slice(&t.offset.to_le_bytes());
        bytes[48..56].copy_from_slice(&z.to_le_bytes());
        mem.write_bytes(ptr, &bytes).map_err(|_| EFAULT)?;
        Ok(ptr)
    }
}

fn parts(mem: &GuestMemory, p: u64) -> Option<[i32; 9]> {
    if p == 0 {
        return None;
    }
    let b = mem.read_bytes(p, 36).ok()?;
    Some(std::array::from_fn(|i| {
        i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}

fn result(r: Result<u64, u32>, failure: u64) -> StubOutcome {
    match r {
        Ok(n) => StubOutcome::Return(n),
        Err(errno) => StubOutcome::ReturnWithErrno {
            value: failure,
            errno,
        },
    }
}

// The boot path uses %Z, not locale-dependent date rendering. Render literals,
// %% and %Z exactly; unsupported directives or insufficient room return zero
// without writing a partial or made-up result.
fn format_zone(mem: &mut GuestMemory, dst: u64, size: u64, fmt: u64, tm: u64) -> Result<u64, u32> {
    if size == 0 {
        return Ok(0);
    }
    if dst == 0 || fmt == 0 || tm == 0 || !mem.is_mapped(tm, TM as u64) {
        return Err(EFAULT);
    }
    let f = mem.read_cstring(fmt, 1024).map_err(|_| EFAULT)?;
    let zp = mem.read_u64(tm + 48).map_err(|_| EFAULT)?;
    let zone = if zp == 0 {
        String::new()
    } else {
        mem.read_cstring(zp, 4097).map_err(|_| EFAULT)?
    };
    let mut out = String::new();
    let mut chars = f.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c)
        } else {
            match chars.next() {
                Some('%') => out.push('%'),
                Some('Z') => out.push_str(&zone),
                _ => return Ok(0),
            }
        }
        if out.len() as u64 >= size {
            return Ok(0);
        }
    }
    let n = out.len() as u64;
    out.push('\0');
    mem.write_bytes(dst, out.as_bytes()).map_err(|_| EFAULT)?;
    Ok(n)
}

pub(super) fn install(reg: &mut StubRegistry) {
    let arena = Arc::new(Mutex::new(Arena::default()));
    for (name, local, reentrant) in [
        ("gmtime", false, false),
        ("gmtime_r", false, true),
        ("localtime", true, false),
        ("localtime_r", true, true),
    ] {
        let arena = arena.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                result(
                    (|| {
                        if a.args[0] == 0 {
                            return Err(EFAULT);
                        }
                        let t = mem.read_u64(a.args[0]).map_err(|_| EFAULT)? as i64;
                        let v = if local { local_at(t) } else { utc_at(t) }.ok_or(EOVERFLOW)?;
                        arena
                            .lock()
                            .unwrap()
                            .put(mem, reentrant.then_some(a.args[1]), &v)
                    })(),
                    0,
                )
            }),
        );
    }
    for (name, local) in [("mktime", true), ("timegm", false)] {
        let arena = arena.clone();
        reg.register(
            name,
            stub_handler(move |a, mem, _| {
                result(
                    (|| {
                        let p = a.args[0];
                        if !mem.is_mapped(p, TM as u64) {
                            return Err(EFAULT);
                        }
                        let input = parts(mem, p).ok_or(EFAULT)?;
                        let (t, v) = if local {
                            local_mktime(input)
                        } else {
                            utc_mktime(input)
                        }
                        .ok_or(EOVERFLOW)?;
                        arena.lock().unwrap().put(mem, Some(p), &v)?;
                        Ok(t as u64)
                    })(),
                    u64::MAX,
                )
            }),
        );
    }
    reg.register(
        "strftime",
        stub_handler(|a, mem, _| {
            result(
                format_zone(mem, a.args[0], a.args[1], a.args[2], a.args[3]),
                0,
            )
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(r: &mut StubRegistry, m: &mut GuestMemory, name: &str, a: [u64; 4]) -> StubOutcome {
        r.dispatch(name, [a[0], a[1], a[2], a[3], 0, 0, 0, 0], 0, 0, 0, m)
            .unwrap()
    }
    fn value(x: StubOutcome) -> u64 {
        match x {
            StubOutcome::Return(v) => v,
            x => panic!("{x:?}"),
        }
    }

    #[test]
    fn darwin_calendar_utc_negative_leap_and_stable_guest_zone() {
        let mut r = StubRegistry::new();
        install(&mut r);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        let mut fixed = 0;
        for (t, want) in [
            (-1i64, [59, 59, 23, 31, 11, 69, 3, 364, 0]),
            (0, [0, 0, 0, 1, 0, 70, 4, 0, 0]),
            (951782400, [0, 0, 0, 29, 1, 100, 2, 59, 0]),
            (-2203891200, [0, 0, 0, 1, 2, 0, 4, 59, 0]),
        ] {
            m.write_u64(0x1000, t as u64).unwrap();
            let p = value(call(&mut r, &mut m, "_gmtime", [0x1000, 0, 0, 0]));
            assert_ne!(p, 0);
            if fixed != 0 {
                assert_eq!(p, fixed)
            }
            fixed = p;
            assert_eq!(parts(&m, p), Some(want));
            assert_eq!(m.read_u64(p + 40).unwrap(), 0);
            let z = m.read_u64(p + 48).unwrap();
            assert_eq!(m.read_cstring(z, 8).unwrap(), "GMT");
            assert_eq!(
                value(call(&mut r, &mut m, "_gmtime_r", [0x1000, 0x1100, 0, 0])),
                0x1100
            );
            assert_eq!(
                value(call(&mut r, &mut m, "_timegm", [0x1100, 0, 0, 0])),
                t as u64
            );
        }
        m.write_bytes(0x1200, b"[%Z]%%\0").unwrap();
        assert_eq!(
            value(call(
                &mut r,
                &mut m,
                "_strftime",
                [0x1240, 7, 0x1200, fixed]
            )),
            6
        );
        assert_eq!(m.read_cstring(0x1240, 8).unwrap(), "[GMT]%");
        assert_eq!(
            value(call(
                &mut r,
                &mut m,
                "_strftime",
                [0x1240, 6, 0x1200, fixed]
            )),
            0
        );
        assert!(matches!(
            call(&mut r, &mut m, "_gmtime_r", [0x1000, 0, 0, 0]),
            StubOutcome::ReturnWithErrno {
                value: 0,
                errno: EFAULT
            }
        ));
        m.write_u64(0x1000, i64::MAX as u64).unwrap();
        assert!(matches!(
            call(&mut r, &mut m, "_gmtime", [0x1000, 0, 0, 0]),
            StubOutcome::ReturnWithErrno {
                value: 0,
                errno: EOVERFLOW
            }
        ));
    }

    #[test]
    fn darwin_calendar_local_round_trip_uses_host_date_not_now() {
        let mut r = StubRegistry::new();
        install(&mut r);
        let mut m = GuestMemory::new();
        m.map_region(0x1000, 0x1000);
        for t in [946728000i64, 962452800, 1751328000] {
            m.write_u64(0x1000, t as u64).unwrap();
            let p = value(call(&mut r, &mut m, "_localtime_r", [0x1000, 0x1100, 0, 0]));
            let h = local_at(t).unwrap();
            assert_eq!(p, 0x1100);
            assert_eq!(parts(&m, p), Some(h.parts));
            assert_eq!(m.read_u64(p + 40).unwrap() as i64, h.offset);
            let z = m.read_u64(p + 48).unwrap();
            assert_eq!(m.read_cstring(z, 4097).unwrap(), h.zone);
            assert_eq!(
                value(call(&mut r, &mut m, "_mktime", [p, 0, 0, 0])),
                t as u64
            );
        }
    }
}
