//! Timestamps as bitx prints them (legacy's JS `Date` formats): ISO-8601 parsing, local date formats, durations and
//! ages. A pure lib (crates/caps/README.md): no bit-core, no capability.

/// Milliseconds since the epoch of an ISO-8601 timestamp (`2026-11-07T10:00:00.000Z`, an offset, or none -
/// taken as UTC)
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    // JS `Date.toString()` (`Fri Nov 06 2026 00:02:00 GMT+0200 (Israel Standard Time)`), as some servers return it:
    // rewritten to ISO (`2026-11-06T00:02:00+0200`), which JS's Date parses as well
    if let Some(iso) = js_date_string_to_iso(s) {
        return parse_iso_ms(&iso);
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let (mut h, mut mi, mut sec, mut ms, mut offset_min) = (0, 0, 0, 0i64, 0i64);
    if s.len() > 10 {
        if !matches!(s.as_bytes()[10], b'T' | b' ') {
            return None;
        }
        h = num(11..13)?;
        mi = num(14..16)?;
        let mut rest = &s[16..];
        if let Some(r) = rest.strip_prefix(':') {
            sec = r.get(0..2)?.parse().ok()?;
            rest = &r[2..];
        }
        if let Some(r) = rest.strip_prefix('.') {
            let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
            ms = format!("{digits:0<3}")[..3].parse().ok()?;
            rest = &r[digits.len()..];
        }
        match rest {
            "" | "Z" | "z" => {}
            tz => {
                let sign = match tz.as_bytes()[0] {
                    b'+' => 1,
                    b'-' => -1,
                    _ => return None,
                };
                let tz = tz[1..].replace(':', "");
                offset_min = sign * (tz.get(0..2)?.parse::<i64>().ok()? * 60 + tz.get(2..4).unwrap_or("0").parse::<i64>().ok()?);
            }
        }
    }
    // days from the civil date (Howard Hinnant's algorithm)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + sec) - offset_min * 60) * 1000 + ms)
}

fn js_date_string_to_iso(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    let (mon, day, year, time, gmt) = (parts.get(1)?, parts.get(2)?, parts.get(3)?, parts.get(4)?, parts.get(5)?);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = MONTHS.iter().position(|x| x == mon)? + 1;
    let offset = gmt.strip_prefix("GMT")?;
    if year.len() != 4 || time.len() != 8 || day.parse::<u32>().is_err() {
        return None;
    }
    Some(format!("{year}-{m:02}-{:0>2}T{time}{}", day, if offset.is_empty() { "Z" } else { offset }))
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default()
}

/// Milliseconds since the epoch, as the decimal string legacy's logs record (their `date` fields).
pub fn now_ms() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}

/// Milliseconds since the epoch, as a number ([`now_ms`] parsed; 0 if it can't be).
pub fn now() -> u64 {
    now_ms().parse().unwrap_or(0)
}

/// JS `new Date(s).toLocaleString()` in en-US, in the local time zone: `11/7/2026, 3:04:05 PM`
/// (`Invalid Date` when it doesn't parse)
pub fn format_local(s: &str) -> String {
    let Some(ms) = parse_iso_ms(s) else { return "Invalid Date".into() };
    let (y, mo, d, h, mi, sec) = local_parts(ms.div_euclid(1000));
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{mo}/{d}/{y}, {h12}:{mi:02}:{sec:02} {ampm}")
}

/// `YYYY-MM-DD HH:mm:ss` in the local time zone, from ms since epoch (legacy log's moment format)
pub fn format_local_datetime(ms: i64) -> String {
    let (y, mo, d, h, mi, sec) = local_parts(ms.div_euclid(1000));
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{sec:02}")
}

#[cfg(unix)]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    (tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1, tm.tm_mday as i64, tm.tm_hour as i64, tm.tm_min as i64, tm.tm_sec as i64)
}

#[cfg(windows)]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_s(&mut tm, &t) } != 0 {
        return utc_parts(secs);
    }
    (tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1, tm.tm_mday as i64, tm.tm_hour as i64, tm.tm_min as i64, tm.tm_sec as i64)
}

#[cfg(not(any(unix, windows)))]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    utc_parts(secs)
}

#[cfg(not(unix))]
fn utc_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let t = secs.rem_euclid(86_400);
    (yoe + era * 400 + i64::from(month <= 2), month, day, t / 3600, t % 3600 / 60, t % 60)
}

/// A job's run time: `42s`, `3m 5s`, `2h 10m` (until now while it runs; `-` without a start)
pub fn format_duration(started_at: Option<&str>, finished_at: Option<&str>) -> String {
    let Some(start) = started_at.and_then(parse_iso_ms) else { return "-".into() };
    let end = finished_at.and_then(parse_iso_ms).unwrap_or_else(epoch_ms);
    let ms = end - start;
    if ms < 0 {
        return "-".into();
    }
    let seconds = ms / 1000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m {}s", seconds % 60);
    }
    format!("{}h {}m", minutes / 60, minutes % 60)
}

/// How long ago: `just now`, `2 minutes ago`, `3 days ago`
pub fn format_age(timestamp: &str) -> String {
    let Some(at) = parse_iso_ms(timestamp) else { return "just now".into() };
    let ms = epoch_ms() - at;
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    let seconds = ms / 1000;
    if ms < 0 || seconds < 60 {
        return "just now".into();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return plural(hours, "hour");
    }
    plural(hours / 24, "day")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_durations() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_iso_ms("2026-11-07T10:00:00+02:00"), parse_iso_ms("2026-11-07T08:00:00Z"));
        assert_eq!(format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:00:42Z")), "42s");
        assert_eq!(format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:03:05Z")), "3m 5s");
        assert_eq!(format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T02:10:00Z")), "2h 10m");
        assert_eq!(format_duration(None, None), "-");
        assert_eq!(format_local("garbage"), "Invalid Date");
        assert_eq!(parse_iso_ms("Fri Nov 06 2026 00:02:00 GMT+0200 (Israel Standard Time)"), parse_iso_ms("2026-11-05T22:02:00Z"));
        assert_eq!(format_age("2000-01-01T00:00:00Z").split(' ').nth(1), Some("days"));
    }
}
