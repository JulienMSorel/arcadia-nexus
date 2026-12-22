//! Dates, sizes and times the way the explorer writes them: "hoy, 10:42",
//! "2 dic 2026", "2,1 de 4,7 GB", "queda 1 min". Pure, except
//! [`local_time`].

use std::time::Duration;

use crate::i18n::Texts;
use crate::view::{bytes_text, relative_time};

/// A date and time on the clock on the wall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl Civil {
    /// Days since 1970-01-01 of this date (Howard Hinnant's algorithm).
    fn day_number(&self) -> i64 {
        let y = if self.month <= 2 {
            self.year - 1
        } else {
            self.year
        };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }
}

/// Unix seconds as a UTC date.
#[cfg(any(test, not(windows)))]
pub fn utc(unix: i64) -> Civil {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    Civil {
        year: yoe + era * 400 + i64::from(month <= 2),
        month: month as u32,
        day: (doy - (153 * mp + 2) / 5 + 1) as u32,
        hour: secs / 3600,
        minute: secs / 60 % 60,
    }
}

/// Unix seconds in this PC's time zone (with the summer time that held
/// then); `None` for a time Windows cannot express.
#[cfg(windows)]
pub fn local_time(unix: i64) -> Option<Civil> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // 100 ns steps since 1601.
    let ticks = unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let ticks = u64::try_from(ticks).ok()?;
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: SYSTEMTIME is plain numbers; all pointers are to live
    // locals, and a null time zone means the current one.
    let time = unsafe {
        let mut universal: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&file, &mut universal) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) == 0
        {
            return None;
        }
        local
    };
    Some(Civil {
        year: i64::from(time.wYear),
        month: u32::from(time.wMonth),
        day: u32::from(time.wDay),
        hour: u32::from(time.wHour),
        minute: u32::from(time.wMinute),
    })
}

#[cfg(not(windows))]
pub fn local_time(unix: i64) -> Option<Civil> {
    Some(utc(unix))
}

/// When a file changed: "hace 5 min", "hoy, 10:42", "ayer, 22:15",
/// "2 dic 2026". `clock` is [`local_time`].
pub fn when(
    t: &Texts,
    unix: Option<i64>,
    now: u64,
    clock: impl Fn(i64) -> Option<Civil>,
) -> String {
    let nothing = || "—".to_string();
    let Some(unix) = unix else { return nothing() };
    let ago = now as i64 - unix;
    if (0..3600).contains(&ago) {
        return relative_time(t, ago as u64);
    }
    let (Some(at), Some(today)) = (clock(unix), clock(now as i64)) else {
        return nothing();
    };
    let time = format!("{:02}:{:02}", at.hour, at.minute);
    match today.day_number() - at.day_number() {
        0 => t.tf("files.date.today", &[("time", &time)]),
        1 => t.tf("files.date.yesterday", &[("time", &time)]),
        _ => {
            let months = t.t("files.date.months");
            let month = months
                .split(' ')
                .nth(at.month.saturating_sub(1) as usize)
                .unwrap_or_default();
            t.tf(
                "files.date.day",
                &[
                    ("day", &at.day.to_string()),
                    ("month", month),
                    ("year", &at.year.to_string()),
                ],
            )
        }
    }
}

/// "2,1 de 4,7 GB", "800 MB de 4,7 GB".
pub fn progress(t: &Texts, done: u64, total: Option<u64>) -> String {
    let Some(total) = total else {
        return bytes_text(t, done);
    };
    let (a, b) = (bytes_text(t, done.min(total)), bytes_text(t, total));
    let unit = |s: &str| s.rsplit_once(' ').map(|(_, u)| u.to_string());
    let a = match a.rsplit_once(' ') {
        Some((number, u)) if Some(u.to_string()) == unit(&b) => number.to_string(),
        _ => a.clone(),
    };
    t.tf("files.transfers.of", &[("done", &a), ("total", &b)])
}

/// "queda 1 min", "quedan 25 s", "quedan 2 h 5 min".
pub fn time_left(t: &Texts, left: Duration) -> String {
    let secs = left.as_secs();
    let part = |n: u64, key: &str| t.tf(key, &[("n", &n.to_string())]);
    let (amount, one) = if secs < 60 {
        (part(secs.max(1), "agent.time.seconds"), secs <= 1)
    } else if secs < 3600 {
        let min = secs.div_ceil(60);
        (part(min, "agent.time.minutes"), min == 1)
    } else if secs < 48 * 3600 {
        let (h, min) = (secs / 3600, secs / 60 % 60);
        let mut text = part(h, "agent.time.hours");
        if min > 0 {
            text = format!("{text} {}", part(min, "agent.time.minutes"));
        }
        (text, h == 1 && min == 0)
    } else {
        (part(secs / 86_400, "agent.time.days"), false)
    };
    let key = if one {
        "files.transfers.left.one"
    } else {
        "files.transfers.left"
    };
    t.tf(key, &[("time", &amount)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    /// 2026-12-22 15:00 UTC.
    const NOW: u64 = 1_797_951_600;

    #[test]
    fn dates_in_both_languages() {
        let (es, en) = (Texts::new(Lang::Es), Texts::new(Lang::En));
        assert_eq!(
            utc(NOW as i64),
            Civil {
                year: 2026,
                month: 12,
                day: 22,
                hour: 15,
                minute: 0
            }
        );
        let show = |t: &Texts, ago: i64| when(t, Some(NOW as i64 - ago), NOW, |u| Some(utc(u)));
        assert_eq!(show(&es, 5 * 60), "hace 5 min");
        assert_eq!(show(&es, 4 * 3600 + 18 * 60), "hoy, 10:42");
        assert_eq!(show(&es, 16 * 3600 + 45 * 60), "ayer, 22:15");
        assert_eq!(show(&en, 16 * 3600 + 45 * 60), "yesterday, 22:15");
        assert_eq!(show(&es, 20 * 86_400), "2 dic 2026");
        assert_eq!(show(&en, 20 * 86_400), "Dec 2, 2026");
        // A clock that is ahead: the date, never "in the past".
        assert_eq!(show(&es, -3 * 86_400), "25 dic 2026");
        assert_eq!(show(&es, -60), "hoy, 15:01");
        assert_eq!(when(&es, None, NOW, |u| Some(utc(u))), "—");
        assert_eq!(when(&es, Some(0), NOW, |_| None), "—");
        assert_eq!(
            when(&es, Some(-86_400), NOW, |u| Some(utc(u))),
            "31 dic 1969"
        );
        for t in [&es, &en] {
            assert_eq!(t.t("files.date.months").split(' ').count(), 12);
        }
    }

    #[test]
    fn day_numbers_match_the_calendar() {
        for days in [-800_000, -1, 0, 59, 60, 11_016, 20_809, 2_932_896] {
            assert_eq!(utc(days * 86_400).day_number(), days);
        }
        assert_eq!(utc(951_782_400).day, 29); // 2000-02-29
    }

    #[test]
    fn this_pcs_clock_works() {
        let here = local_time(NOW as i64).unwrap();
        assert_eq!((here.year, here.month), (2026, 12));
        assert_eq!(local_time(i64::MAX), None);
    }

    #[test]
    fn amounts_and_time_left() {
        let es = Texts::new(Lang::Es);
        const GB: u64 = 1 << 30;
        assert_eq!(
            progress(&es, GB * 21 / 10, Some(GB * 47 / 10)),
            "2,1 de 4,7 GB"
        );
        assert_eq!(
            progress(&es, 800 << 20, Some(GB * 47 / 10)),
            "800 MB de 4,7 GB"
        );
        assert_eq!(progress(&es, 5, None), "5 B");
        assert_eq!(progress(&es, 9, Some(5)), "5 de 5 B");
        let left = |s| time_left(&es, Duration::from_secs(s));
        assert_eq!(left(0), "queda 1 s");
        assert_eq!(left(25), "quedan 25 s");
        assert_eq!(left(60), "queda 1 min");
        assert_eq!(left(61), "quedan 2 min");
        assert_eq!(left(3600), "queda 1 h");
        assert_eq!(left(2 * 3600 + 300), "quedan 2 h 5 min");
        assert_eq!(left(200 * 3600), "quedan 8 d");
    }
}
