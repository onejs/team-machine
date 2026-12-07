use anyhow::Result;

pub use tm_machine::time::parse_duration_ms;

pub fn parse_since_cutoff_ms(value: &str, now_ms: u64) -> Result<u64> {
    let duration = parse_duration_ms(value)?;
    Ok(now_ms.saturating_sub(duration))
}

pub fn format_timestamp_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let second_of_day = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3_600;
    let minute = (second_of_day % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}Z")
}

pub fn parse_rfc3339_ms(value: &str) -> Option<u64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let year = parse_digits(value, 0, 4)? as i32;
    expect(value, 4, b'-')?;
    let month = parse_digits(value, 5, 7)? as u32;
    expect(value, 7, b'-')?;
    let day = parse_digits(value, 8, 10)? as u32;
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let hour = parse_digits(value, 11, 13)?;
    expect(value, 13, b':')?;
    let minute = parse_digits(value, 14, 16)?;
    expect(value, 16, b':')?;
    let second = parse_digits(value, 17, 19)?;
    let mut idx = 19;
    let mut millis = 0_u64;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac = &value[start..idx];
        let mut scale = 100;
        for ch in frac.chars().take(3) {
            millis += ch.to_digit(10)? as u64 * scale;
            scale /= 10;
        }
    }

    let offset_seconds: i64 = match bytes.get(idx) {
        Some(b'Z' | b'z') => 0,
        Some(b'+') | Some(b'-') => {
            let sign = if bytes[idx] == b'+' { 1 } else { -1 };
            let hh = parse_digits(value, idx + 1, idx + 3)? as i64;
            expect(value, idx + 3, b':')?;
            let mm = parse_digits(value, idx + 4, idx + 6)? as i64;
            sign * (hh * 3_600 + mm * 60)
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let local_seconds = days * 86_400 + hour as i64 * 3_600 + minute as i64 * 60 + second as i64;
    let utc_seconds = local_seconds - offset_seconds;
    (utc_seconds >= 0).then_some(utc_seconds as u64 * 1_000 + millis)
}

fn parse_digits(value: &str, start: usize, end: usize) -> Option<u64> {
    let s = value.get(start..end)?;
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

fn expect(value: &str, idx: usize, byte: u8) -> Option<()> {
    (value.as_bytes().get(idx) == Some(&byte)).then_some(())
}

fn days_from_civil(mut year: i32, month: u32, day: u32) -> i64 {
    year -= (month <= 2) as i32;
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i32;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) as i64
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + (m <= 2) as i64;
    (year as i32, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_parser_accepts_supported_durations_and_timestamps() {
        {
            assert_eq!(parse_duration_ms("3d").unwrap(), 259_200_000);
            assert_eq!(parse_duration_ms("12h").unwrap(), 43_200_000);
            assert_eq!(parse_duration_ms("5m").unwrap(), 300_000);
            assert_eq!(parse_duration_ms("4h30m").unwrap(), 16_200_000);
            assert!(parse_duration_ms("soon").is_err());
            assert!(parse_duration_ms("4 30m").is_err());
        }

        {
            assert_eq!(
                parse_rfc3339_ms("2024-06-12T18:05:00Z"),
                Some(1_718_215_500_000)
            );
            assert_eq!(
                parse_rfc3339_ms("2024-06-12T08:05:00-10:00"),
                Some(1_718_215_500_000)
            );
            assert_eq!(
                parse_rfc3339_ms("2024-06-12T18:05:00.123Z"),
                Some(1_718_215_500_123)
            );
        }
    }
}
