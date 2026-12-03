//! Policy evaluation: working hours and excluded applications.
//!
//! The policy is always pulled from the server; nothing here decides it locally. These helpers
//! only answer "is now inside the working hours?" and "is this app excluded?".

use chrono::{DateTime, Datelike, NaiveTime, Utc, Weekday};
use chrono_tz::Tz;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub days: Vec<Weekday>,
    pub start: NaiveTime,
    pub end: NaiveTime,
}

#[derive(Debug, Clone)]
pub struct WorkingHours {
    pub windows: Vec<Window>,
    pub tz: Tz,
    /// Entries the agent could not understand. Logged so a format mismatch is visible.
    pub unparsed: usize,
}

fn weekday_from_value(v: &Value) -> Option<Weekday> {
    match v {
        // JavaScript convention (Date.getDay): 0 = Sunday. 7 is also accepted as Sunday.
        Value::Number(n) => match n.as_u64()? {
            0 | 7 => Some(Weekday::Sun),
            1 => Some(Weekday::Mon),
            2 => Some(Weekday::Tue),
            3 => Some(Weekday::Wed),
            4 => Some(Weekday::Thu),
            5 => Some(Weekday::Fri),
            6 => Some(Weekday::Sat),
            _ => None,
        },
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            if let Ok(n) = s.parse::<u64>() {
                return weekday_from_value(&Value::from(n));
            }
            match s.get(..3)? {
                "mon" => Some(Weekday::Mon),
                "tue" => Some(Weekday::Tue),
                "wed" => Some(Weekday::Wed),
                "thu" => Some(Weekday::Thu),
                "fri" => Some(Weekday::Fri),
                "sat" => Some(Weekday::Sat),
                "sun" => Some(Weekday::Sun),
                _ => None,
            }
        }
        _ => None,
    }
}

fn time_from_value(v: Option<&Value>) -> Option<NaiveTime> {
    let s = v?.as_str()?.trim();
    NaiveTime::parse_from_str(s, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(s, "%H:%M:%S"))
        .ok()
        .or_else(|| if s == "24:00" { NaiveTime::from_hms_opt(23, 59, 59) } else { None })
}

fn first<'a>(o: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k))
}

fn parse_entry(v: &Value) -> Option<Window> {
    let o = v.as_object()?;
    if let Some(Value::Bool(false)) = o.get("enabled") {
        return Some(Window { days: vec![], start: NaiveTime::MIN, end: NaiveTime::MIN });
    }
    let days: Vec<Weekday> = match first(o, &["days", "weekdays"]) {
        Some(Value::Array(a)) => a.iter().filter_map(weekday_from_value).collect(),
        _ => first(o, &["day", "weekday", "day_of_week", "dayOfWeek"]).and_then(weekday_from_value).into_iter().collect(),
    };
    let start = time_from_value(first(o, &["start", "start_time", "startTime", "from", "open"]))?;
    let end = time_from_value(first(o, &["end", "end_time", "endTime", "to", "close"]))?;
    if days.is_empty() {
        return None;
    }
    Some(Window { days, start, end })
}

impl WorkingHours {
    pub fn parse(entries: &[Value], timezone: &str) -> Self {
        let tz: Tz = timezone.parse().unwrap_or(Tz::UTC);
        let mut windows = Vec::new();
        let mut unparsed = 0;
        for e in entries {
            match parse_entry(e) {
                Some(w) => windows.push(w),
                None => unparsed += 1,
            }
        }
        Self { windows, tz, unparsed }
    }

    /// An empty schedule means no restriction. A schedule we could not read at all is also treated
    /// as no restriction (and logged), so a format change can never silently stop timekeeping.
    pub fn is_open(&self, now: DateTime<Utc>) -> bool {
        if self.windows.is_empty() {
            return true;
        }
        let local = now.with_timezone(&self.tz);
        let t = local.time();
        let today = local.weekday();
        let yesterday = today.pred();
        self.windows.iter().any(|w| {
            if w.start <= w.end {
                w.days.contains(&today) && t >= w.start && t < w.end
            } else {
                // Crosses midnight, e.g. 22:00 to 06:00.
                (w.days.contains(&today) && t >= w.start) || (w.days.contains(&yesterday) && t < w.end)
            }
        })
    }
}

fn norm_app(s: &str) -> String {
    let s = s.trim().to_ascii_lowercase();
    s.strip_suffix(".exe").unwrap_or(&s).to_string()
}

/// Matches `excluded_applications` against the display name ("1Password") or the executable
/// ("1Password.exe" / "1password"), case-insensitively.
pub fn is_app_excluded(app_name: &str, app_identifier: &str, excluded: &[String]) -> bool {
    let name = norm_app(app_name);
    let exe = norm_app(app_identifier);
    excluded.iter().map(|e| norm_app(e)).filter(|e| !e.is_empty()).any(|e| e == name || e == exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        chrono_tz::Australia::Sydney.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn empty_is_always_open() {
        let wh = WorkingHours::parse(&[], "Australia/Sydney");
        assert!(wh.is_open(at(2026, 12, 6, 3, 0)));
    }

    #[test]
    fn weekday_window_in_policy_timezone() {
        let wh = WorkingHours::parse(
            &[serde_json::json!({"days": ["mon","tue","wed","thu","fri"], "start": "09:00", "end": "17:30"})],
            "Australia/Sydney",
        );
        assert_eq!(wh.unparsed, 0);
        // 2026-12-03 is a Thursday.
        assert!(wh.is_open(at(2026, 12, 3, 9, 0)));
        assert!(wh.is_open(at(2026, 12, 3, 17, 29)));
        assert!(!wh.is_open(at(2026, 12, 3, 17, 30)));
        assert!(!wh.is_open(at(2026, 12, 3, 8, 59)));
        assert!(!wh.is_open(at(2026, 12, 5, 10, 0))); // Saturday
    }

    #[test]
    fn per_day_entries_and_numeric_days() {
        let wh = WorkingHours::parse(
            &[serde_json::json!({"day": 6, "start": "10:00", "end": "14:00"}), serde_json::json!({"nonsense": true})],
            "Australia/Sydney",
        );
        assert_eq!(wh.unparsed, 1);
        assert!(wh.is_open(at(2026, 12, 5, 11, 0))); // Saturday
        assert!(!wh.is_open(at(2026, 12, 6, 11, 0))); // Sunday
    }

    #[test]
    fn overnight_window() {
        let wh = WorkingHours::parse(&[serde_json::json!({"days": ["fri"], "start": "22:00", "end": "06:00"})], "Australia/Sydney");
        assert!(wh.is_open(at(2026, 12, 4, 23, 0))); // Friday night
        assert!(wh.is_open(at(2026, 12, 5, 5, 0))); // early Saturday
        assert!(!wh.is_open(at(2026, 12, 5, 7, 0)));
    }

    #[test]
    fn app_exclusion_matching() {
        let ex = vec!["1Password".to_string()];
        assert!(is_app_excluded("1Password", "1Password.exe", &ex));
        assert!(is_app_excluded("Something", "1password.EXE", &ex));
        assert!(!is_app_excluded("Google Chrome", "chrome.exe", &ex));
        assert!(is_app_excluded("Google Chrome", "chrome.exe", &["chrome.exe".into()]));
        assert!(!is_app_excluded("Google Chrome", "chrome.exe", &["".into()]));
    }
}
