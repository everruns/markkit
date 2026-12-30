//! Cell values and number-format classification shared by every spreadsheet
//! reader (XLSX, XLSB, XLS, ODS).
//!
//! Decisions:
//! - Only cached values are rendered. A numeric cell is a date or a duration
//!   when its number format says so: a built-in date/time id or a custom code
//!   with date/time tokens; elapsed sections (`[h]`, `[mm]`, `[ss]`) mean a
//!   duration.
//! - Serial dates follow Excel: the 1900 system keeps Excel's fictitious
//!   1900-02-29 (serial 60); the 1904 system counts from 1904-01-01. Serials
//!   outside 0..=2 958 465 (9999-12-31) render as plain numbers.
//! - Output text is stable and locale-free: `YYYY-MM-DD`, `HH:MM:SS`,
//!   `YYYY-MM-DD HH:MM:SS`, durations as `H:MM:SS`.

/// A cell value as read from any spreadsheet container.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Number(f64),
    DateTime(f64),
    Duration(f64),
    Text(String),
    Bool(bool),
    Error(String),
    /// ISO 8601 date or date-time (XLSX `t="d"`, ODS `office:date-value`).
    IsoDate(String),
}

/// How a cell XF's number format presents numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum NumKind {
    #[default]
    Number,
    DateTime,
    Duration,
}

impl NumKind {
    pub(crate) fn apply(self, n: f64) -> Value {
        match self {
            NumKind::Number => Value::Number(n),
            NumKind::DateTime => Value::DateTime(n),
            NumKind::Duration => Value::Duration(n),
        }
    }
}

/// Built-in number formats ([ECMA-376] 18.8.30, [MS-XLS] 2.4.126).
pub(crate) fn builtin_kind(id: u32) -> NumKind {
    match id {
        14..=22 | 27..=36 | 45 | 47 | 50..=58 => NumKind::DateTime,
        46 => NumKind::Duration,
        _ => NumKind::Number,
    }
}

/// Classify a custom number format code: date/time tokens outside quoted
/// literals, escapes and `[...]` sections (except elapsed `[h]`, `[m]`, `[s]`).
pub(crate) fn custom_kind(code: &str) -> NumKind {
    // Only the first section (positive numbers) matters.
    let mut chars = code.chars().peekable();
    let (mut date, mut elapsed) = (false, false);
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                let mut inner = String::new();
                for b in chars.by_ref() {
                    if b == ']' {
                        break;
                    }
                    inner.push(b);
                }
                let lower = inner.to_ascii_lowercase();
                if !lower.is_empty() && lower.chars().all(|c| matches!(c, 'h' | 'm' | 's')) {
                    elapsed = true;
                }
            }
            'y' | 'Y' | 'd' | 'D' | 'h' | 'H' | 's' | 'S' | 'm' | 'M' => date = true,
            _ => {}
        }
    }
    if elapsed {
        NumKind::Duration
    } else if date && !code.eq_ignore_ascii_case("general") {
        NumKind::DateTime
    } else {
        NumKind::Number
    }
}

/// Excel error code ([MS-XLS] 2.5.97 BErr, [MS-XLSB] 2.5.97.2).
pub(crate) fn error_text(code: u8) -> &'static str {
    match code {
        0x00 => "#NULL!",
        0x07 => "#DIV/0!",
        0x0F => "#VALUE!",
        0x17 => "#REF!",
        0x1D => "#NAME?",
        0x24 => "#NUM!",
        0x2A => "#N/A",
        0x2B => "#GETTING_DATA",
        _ => "#ERROR!",
    }
}

/// `RkNumber` ([MS-XLS] 2.5.218, [MS-XLSB] 2.5.122).
pub(crate) fn rk(v: u32) -> f64 {
    let n = if v & 2 != 0 {
        f64::from((v as i32) >> 2)
    } else {
        f64::from_bits(u64::from(v & 0xFFFF_FFFC) << 32)
    };
    if v & 1 != 0 { n / 100.0 } else { n }
}

// ─── Formatting ─────────────────────────────────────────────────────

pub(crate) fn fmt_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// Last serial day Excel supports (9999-12-31 in the 1900 system).
const MAX_SERIAL: f64 = 2_958_465.0;

pub(crate) fn fmt_value(v: &Value, is_1904: bool) -> String {
    match v {
        Value::Number(f) => fmt_float(*f),
        Value::DateTime(f) => fmt_datetime(*f, is_1904),
        Value::Duration(f) => fmt_duration(*f),
        Value::Text(s) | Value::Error(s) => s.clone(),
        Value::IsoDate(s) => s.replacen('T', " ", 1),
        Value::Bool(b) => b.to_string(),
    }
}

fn fmt_duration(v: f64) -> String {
    let total = (v * 86_400.0).round();
    if !total.is_finite() || total.abs() > 1e12 {
        return fmt_float(v);
    }
    let total = total as i64;
    let sign = if total < 0 { "-" } else { "" };
    let t = total.abs();
    format!("{sign}{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
}

fn fmt_datetime(v: f64, is_1904: bool) -> String {
    if !v.is_finite() || !(0.0..=MAX_SERIAL).contains(&v) {
        return fmt_float(v);
    }
    let days = v.floor() as i64;
    // Round to the millisecond, then drop the milliseconds (Excel's precision).
    let ms = ((v - v.floor()) * 86_400_000.0).round() as i64;
    let secs = (ms / 1000).min(86_399);
    let (h, mi, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if v < 1.0 {
        return format!("{h:02}:{mi:02}:{s:02}");
    }
    let (y, mo, d) = serial_date(days, is_1904);
    if secs == 0 {
        format!("{y:04}-{mo:02}-{d:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }
}

/// Calendar date of an Excel serial day.
fn serial_date(days: i64, is_1904: bool) -> (i64, u32, u32) {
    if is_1904 {
        return civil_from_days(days_from_civil(1904, 1, 1) + days);
    }
    match days {
        // Excel's 1900 leap-year bug: serial 60 is 1900-02-29.
        60 => (1900, 2, 29),
        ..60 => civil_from_days(days_from_civil(1899, 12, 31) + days),
        _ => civil_from_days(days_from_civil(1899, 12, 30) + days),
    }
}

/// Days since 1970-01-01 (proleptic Gregorian; H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_format_classification() {
        assert_eq!(builtin_kind(14), NumKind::DateTime);
        assert_eq!(builtin_kind(46), NumKind::Duration);
        assert_eq!(builtin_kind(0), NumKind::Number);
        assert_eq!(custom_kind("yyyy-mm-dd"), NumKind::DateTime);
        assert_eq!(custom_kind("[h]:mm:ss"), NumKind::Duration);
        assert_eq!(custom_kind("\"day\" 0"), NumKind::Number);
        assert_eq!(custom_kind("[Red]0.00"), NumKind::Number);
        assert_eq!(custom_kind("General"), NumKind::Number);
        assert_eq!(custom_kind("0.00;[Red]dd"), NumKind::Number);
    }

    #[test]
    fn rk_numbers() {
        assert_eq!(rk((5 << 2) | 2), 5.0);
        assert_eq!(rk((1234 << 2) | 3), 12.34);
        let bits = 1.5f64.to_bits();
        assert_eq!(rk((bits >> 32) as u32), 1.5);
    }

    #[test]
    fn serial_dates_follow_excel() {
        let f = |v: f64| fmt_datetime(v, false);
        assert_eq!(f(1.0), "1900-01-01");
        assert_eq!(f(59.0), "1900-02-28");
        assert_eq!(f(60.0), "1900-02-29");
        assert_eq!(f(61.0), "1900-03-01");
        assert_eq!(f(366.0), "1900-12-31");
        assert_eq!(f(367.0), "1901-01-01");
        assert_eq!(f(44_927.0), "2023-01-01");
        assert_eq!(f(44_927.5), "2023-01-01 12:00:00");
        assert_eq!(f(0.25), "06:00:00");
        assert_eq!(f(2_958_465.0), "9999-12-31");
        assert_eq!(f(2_958_466.0), "2958466");
        assert_eq!(f(-1.0), "-1");
        assert_eq!(f(f64::NAN), "NaN");
        assert_eq!(fmt_datetime(0.0 + 1.0, true), "1904-01-02");
        assert_eq!(fmt_datetime(43_465.0, true), "2023-01-01");
        // Rounds to the millisecond and never reaches 24:00:00.
        assert_eq!(f(44_927.999_999_999), "2023-01-01 23:59:59");
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(1.5), "36:00:00");
        assert_eq!(fmt_duration(-0.5), "-12:00:00");
        assert_eq!(fmt_duration(1e20), "100000000000000000000");
    }

    #[test]
    fn values() {
        assert_eq!(fmt_value(&Value::Number(3.0), false), "3");
        assert_eq!(fmt_value(&Value::Number(3.25), false), "3.25");
        assert_eq!(fmt_value(&Value::Bool(true), false), "true");
        assert_eq!(
            fmt_value(&Value::IsoDate("2024-01-02T03:04:05".into()), false),
            "2024-01-02 03:04:05"
        );
    }
}
