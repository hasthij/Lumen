//! strftime subset used by Rainmeter Time measures (C locale, like Rainmeter's default).

use windows::Win32::Foundation::SYSTEMTIME;

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

fn days_in(month: u16, year: u16) -> u16 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub fn format(fmt: &str, t: &SYSTEMTIME) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        // `%#d` drops leading zeros, as in MSVC's strftime.
        let trim = chars.peek() == Some(&'#');
        if trim {
            chars.next();
        }
        let Some(spec) = chars.next() else { break };
        let day = DAYS[(t.wDayOfWeek as usize).min(6)];
        let month = MONTHS[(t.wMonth as usize).clamp(1, 12) - 1];
        let h12 = match t.wHour % 12 {
            0 => 12,
            h => h,
        };
        let num = |n: u16| if trim { n.to_string() } else { format!("{n:02}") };
        match spec {
            'a' => out.push_str(&day[..3]),
            'A' => out.push_str(day),
            'b' | 'h' => out.push_str(&month[..3]),
            'B' => out.push_str(month),
            'd' => out.push_str(&num(t.wDay)),
            'H' => out.push_str(&num(t.wHour)),
            'I' => out.push_str(&num(h12)),
            'M' => out.push_str(&num(t.wMinute)),
            'S' => out.push_str(&num(t.wSecond)),
            'm' => out.push_str(&num(t.wMonth)),
            'p' => out.push_str(if t.wHour < 12 { "AM" } else { "PM" }),
            'y' => out.push_str(&num(t.wYear % 100)),
            'Y' => out.push_str(&t.wYear.to_string()),
            'w' => out.push_str(&t.wDayOfWeek.to_string()),
            'u' => out.push_str(&(if t.wDayOfWeek == 0 { 7 } else { t.wDayOfWeek }).to_string()),
            'j' => {
                let before: u16 = (1..t.wMonth).map(|m| days_in(m, t.wYear)).sum();
                let n = before + t.wDay;
                out.push_str(&if trim { n.to_string() } else { format!("{n:03}") });
            }
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// True when the format changes more often than once a minute.
pub fn needs_seconds(fmt: &str) -> bool {
    fmt.contains("%S") || fmt.contains("%#S") || fmt.contains("%c") || fmt.contains("%X") || fmt.contains("%T")
}

/// Parses a Time measure's fixed `TimeStamp` for the formats skins use (`%D`/`%m/%d/%y`, `%m/%d/%Y`,
/// `%Y-%m-%d`); the result is a date at midnight with its weekday filled in.
pub fn parse_stamp(text: &str, fmt: &str) -> Option<SYSTEMTIME> {
    let nums: Vec<u16> = text.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (y, m, d) = match fmt.trim() {
        "%D" | "%m/%d/%y" | "%m/%d/%Y" => (*nums.get(2)?, *nums.first()?, *nums.get(1)?),
        "%Y-%m-%d" => (*nums.first()?, *nums.get(1)?, *nums.get(2)?),
        _ => return None,
    };
    let y = if y < 100 { 2000 + y } else { y };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Sakamoto's day-of-week algorithm.
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let yy = i32::from(y) - i32::from(m < 3);
    let dow = (yy + yy / 4 - yy / 100 + yy / 400 + T[usize::from(m) - 1] + i32::from(d)).rem_euclid(7);
    Some(SYSTEMTIME { wYear: y, wMonth: m, wDayOfWeek: dow as u16, wDay: d, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let t = SYSTEMTIME { wYear: 2026, wMonth: 10, wDayOfWeek: 5, wDay: 16, wHour: 17, wMinute: 5, wSecond: 9, wMilliseconds: 0 };
        assert_eq!(format("%I:%M", &t), "05:05");
        assert_eq!(format("%p", &t), "PM");
        assert_eq!(format("%A", &t), "Friday");
        assert_eq!(format("%d %B", &t), "16 October");
        assert_eq!(format("%H", &t), "17");
        assert_eq!(format("%#I", &t), "5");
        let midnight = SYSTEMTIME { wHour: 0, ..t };
        assert_eq!(format("%I %p", &midnight), "12 AM");
        // Oct 16 2026 is day 289 (non-leap), a Friday.
        assert_eq!(format("%j %u", &t), "289 5");
        assert_eq!(format("%u", &SYSTEMTIME { wDayOfWeek: 0, ..t }), "7");
    }

    #[test]
    fn stamp_gives_weekday() {
        // 2020-05-31 was a Sunday.
        let t = parse_stamp("05/31/20", "%D").unwrap();
        assert_eq!((t.wYear, t.wMonth, t.wDay, t.wDayOfWeek), (2020, 5, 31, 0));
        assert_eq!(format("%a", &t), "Sun");
        assert!(parse_stamp("x", "%D").is_none());
    }
}
