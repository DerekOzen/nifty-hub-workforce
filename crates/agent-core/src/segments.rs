//! Turns 1-second foreground samples into application / website / idle segments and switch events.

use crate::api::EventKind;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityKey {
    pub kind: EventKind,
    pub app_name: String,
    pub app_identifier: String,
    /// Registrable domain only, or empty.
    pub domain: String,
}

impl ActivityKey {
    pub fn app(app_name: &str, app_identifier: &str, domain: Option<&str>) -> Self {
        match domain {
            Some(d) if !d.is_empty() => Self {
                kind: EventKind::Website,
                app_name: app_name.into(),
                app_identifier: app_identifier.into(),
                domain: d.into(),
            },
            _ => Self { kind: EventKind::Application, app_name: app_name.into(), app_identifier: app_identifier.into(), domain: String::new() },
        }
    }
    pub fn idle() -> Self {
        Self { kind: EventKind::Idle, app_name: String::new(), app_identifier: String::new(), domain: String::new() }
    }
}

/// A finished piece of activity, with times in local wall-clock time (corrected later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub key: ActivityKey,
    pub started_local: DateTime<Utc>,
    pub duration_seconds: u64,
}

#[derive(Debug, Default)]
pub struct Accumulator {
    current: Option<Segment>,
    /// Last non-idle foreground pair, used to count switches.
    last_pair: Option<ActivityKey>,
}

/// What is happening this second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    /// Not collecting (clocked off, break, paused, excluded app, locked...). Closes any segment.
    Nothing,
    Idle,
    Active(ActivityKey),
}

impl Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds `dt` seconds of the given observation. Returns finished segments, including
    /// zero-length `Switch` segments when the foreground pair changes.
    pub fn observe(&mut self, now_local: DateTime<Utc>, dt: u64, obs: Observation) -> Vec<Segment> {
        let mut out = Vec::new();
        let key = match obs {
            Observation::Nothing => {
                self.close_into(&mut out);
                self.last_pair = None;
                return out;
            }
            Observation::Idle => ActivityKey::idle(),
            Observation::Active(k) => k,
        };
        if dt == 0 {
            return out;
        }
        let same = self.current.as_ref().map(|c| c.key == key).unwrap_or(false);
        if same {
            if let Some(c) = self.current.as_mut() {
                c.duration_seconds += dt;
            }
            return out;
        }
        self.close_into(&mut out);
        if key.kind != EventKind::Idle {
            if let Some(prev) = &self.last_pair {
                if *prev != key {
                    out.push(Segment {
                        key: ActivityKey { kind: EventKind::Switch, ..key.clone() },
                        started_local: now_local,
                        duration_seconds: 0,
                    });
                }
            }
            self.last_pair = Some(key.clone());
        }
        // The sample covers the `dt` seconds ending now.
        let started = now_local - chrono::Duration::seconds(dt as i64);
        self.current = Some(Segment { key, started_local: started, duration_seconds: dt });
        out
    }

    /// Emits the time accumulated so far for the running segment and keeps it running, so
    /// long stretches in one app still reach the server every batch. An idle period is never
    /// split: it is sent as one segment when input resumes (heartbeats report it live).
    pub fn cut(&mut self, now_local: DateTime<Utc>) -> Vec<Segment> {
        let mut out = Vec::new();
        if let Some(c) = self.current.as_mut() {
            if c.duration_seconds > 0 && c.key.kind != EventKind::Idle {
                out.push(c.clone());
                c.started_local = now_local;
                c.duration_seconds = 0;
            }
        }
        out
    }

    /// Closes everything, e.g. at clock-off.
    pub fn finish(&mut self) -> Vec<Segment> {
        let mut out = Vec::new();
        self.close_into(&mut out);
        self.last_pair = None;
        out
    }

    pub fn current_kind(&self) -> Option<EventKind> {
        self.current.as_ref().map(|c| c.key.kind)
    }

    fn close_into(&mut self, out: &mut Vec<Segment>) {
        if let Some(c) = self.current.take() {
            if c.duration_seconds > 0 {
                out.push(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 10, 8, 30, 0).unwrap() + chrono::Duration::seconds(s)
    }
    fn chrome(d: Option<&str>) -> Observation {
        Observation::Active(ActivityKey::app("Google Chrome", "chrome.exe", d))
    }

    #[test]
    fn segments_per_app_domain_pair_with_switches() {
        let mut a = Accumulator::new();
        let mut out = vec![];
        for s in 1..=145 {
            out.extend(a.observe(t(s), 1, chrome(None)));
        }
        for s in 146..=237 {
            out.extend(a.observe(t(s), 1, chrome(Some("google.com"))));
        }
        out.extend(a.finish());
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].key.kind, EventKind::Application);
        assert_eq!(out[0].duration_seconds, 145);
        assert_eq!(out[0].started_local, t(0));
        assert_eq!(out[1].key.kind, EventKind::Switch);
        assert_eq!(out[2].key.kind, EventKind::Website);
        assert_eq!(out[2].key.domain, "google.com");
        assert_eq!(out[2].duration_seconds, 92);
    }

    #[test]
    fn idle_opens_segment_and_input_closes_it_without_a_switch() {
        let mut a = Accumulator::new();
        let mut out = vec![];
        for s in 1..=10 {
            out.extend(a.observe(t(s), 1, chrome(None)));
        }
        for s in 11..=20 {
            out.extend(a.observe(t(s), 1, Observation::Idle));
        }
        for s in 21..=25 {
            out.extend(a.observe(t(s), 1, chrome(None)));
        }
        out.extend(a.finish());
        let kinds: Vec<_> = out.iter().map(|s| s.key.kind).collect();
        assert_eq!(kinds, vec![EventKind::Application, EventKind::Idle, EventKind::Application]);
        assert_eq!(out[1].duration_seconds, 10);
    }

    #[test]
    fn nothing_produces_no_events() {
        let mut a = Accumulator::new();
        let mut out = vec![];
        for s in 1..=60 {
            out.extend(a.observe(t(s), 1, Observation::Nothing));
        }
        out.extend(a.finish());
        assert!(out.is_empty());
    }

    #[test]
    fn cut_emits_partial_time_and_keeps_running() {
        let mut a = Accumulator::new();
        for s in 1..=30 {
            a.observe(t(s), 1, chrome(None));
        }
        let c = a.cut(t(30));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].duration_seconds, 30);
        for s in 31..=40 {
            assert!(a.observe(t(s), 1, chrome(None)).is_empty());
        }
        let f = a.finish();
        assert_eq!(f[0].duration_seconds, 10);
        assert_eq!(f[0].started_local, t(30));
    }
}
