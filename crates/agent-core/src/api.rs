//! Wire types for the Nifty Hub `workforceAgent` endpoint.
//!
//! Every call is one POST to the same URL with an `action` field in the JSON body.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize};

pub const DEFAULT_ENDPOINT: &str = "https://niftyhub.ai/functions/workforceAgent";

/// Formats a timestamp the way the server expects: `2026-10-10T08:31:02Z`.
pub fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    Enroll {
        enrollment_code: String,
        device_name: String,
        platform: String,
        os_version: String,
        agent_version: String,
    },
    Policy {},
    Acknowledge {
        policy_version: String,
        method: String,
    },
    SessionStart {
        work_location: String,
        /// Only sent when the clock-on happened while offline and is being delivered late.
        #[serde(skip_serializing_if = "Option::is_none")]
        started_at: Option<String>,
    },
    SessionHeartbeat {
        session_id: String,
        state: String,
        active_seconds_delta: u64,
        idle_seconds_delta: u64,
        break_seconds_delta: u64,
    },
    Events {
        session_id: String,
        events: Vec<Event>,
    },
    Screenshot {
        session_id: String,
        /// Client id so a retried upload can be recognised as a duplicate (ignored if unsupported).
        screenshot_id: String,
        captured_at: String,
        app_name: String,
        mime: String,
        width: u32,
        height: u32,
        image_base64: String,
    },
    SessionEnd {
        session_id: String,
        reason: String,
        /// Only sent when the clock-off is being delivered late (after shutdown or offline).
        #[serde(skip_serializing_if = "Option::is_none")]
        ended_at: Option<String>,
    },
}

impl Request {
    pub fn action(&self) -> &'static str {
        match self {
            Request::Enroll { .. } => "enroll",
            Request::Policy {} => "policy",
            Request::Acknowledge { .. } => "acknowledge",
            Request::SessionStart { .. } => "session_start",
            Request::SessionHeartbeat { .. } => "session_heartbeat",
            Request::Events { .. } => "events",
            Request::Screenshot { .. } => "screenshot",
            Request::SessionEnd { .. } => "session_end",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Application,
    Website,
    Idle,
    Switch,
}

/// One activity event. Never contains a window title, a URL path or any typed content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub event_id: String,
    pub occurred_at: String,
    pub kind: EventKind,
    pub app_name: String,
    pub app_identifier: String,
    pub domain: String,
    pub duration_seconds: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnrollResponse {
    pub device_token: String,
    #[serde(default, deserialize_with = "string_or_number_opt")]
    pub device_id: Option<String>,
    #[serde(default)]
    pub employee_name: Option<String>,
    #[serde(default)]
    pub heartbeat_interval_seconds: Option<u64>,
}

fn default_true() -> bool {
    true
}
fn d120() -> u64 {
    120
}
fn d300() -> u64 {
    300
}
fn d30() -> u64 {
    30
}
fn d60() -> u64 {
    60
}
fn dtz() -> String {
    "UTC".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    #[serde(default = "default_true")]
    pub monitoring_enabled: bool,
    #[serde(default = "default_true")]
    pub screenshots_enabled: bool,
    #[serde(default = "d120")]
    pub screenshot_interval_seconds: u64,
    #[serde(default = "d300")]
    pub idle_threshold_seconds: u64,
    #[serde(default = "d30")]
    pub heartbeat_interval_seconds: u64,
    #[serde(default = "d60")]
    pub event_batch_seconds: u64,
    #[serde(default = "dtz")]
    pub timezone: String,
    #[serde(default)]
    pub working_hours: Vec<serde_json::Value>,
    #[serde(default)]
    pub excluded_applications: Vec<String>,
    #[serde(default)]
    pub excluded_domains: Vec<String>,
    #[serde(default)]
    pub require_policy_acknowledgement: bool,
    #[serde(default, deserialize_with = "string_or_number")]
    pub policy_version: String,
    #[serde(default)]
    pub policy_text: String,
    /// Set by the server if it tracks acknowledgement itself (optional).
    #[serde(default)]
    pub acknowledged: Option<bool>,
}

impl Policy {
    /// Intervals are clamped so a bad policy value can never make the agent spin.
    pub fn screenshot_interval(&self) -> u64 {
        self.screenshot_interval_seconds.max(30)
    }
    pub fn heartbeat_interval(&self) -> u64 {
        self.heartbeat_interval_seconds.clamp(10, 600)
    }
    pub fn batch_interval(&self) -> u64 {
        self.event_batch_seconds.clamp(10, 900)
    }
    pub fn idle_threshold(&self) -> u64 {
        self.idle_threshold_seconds.max(30)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionStartResponse {
    #[serde(deserialize_with = "string_or_number")]
    pub session_id: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub resumed: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HeartbeatResponse {
    #[serde(default)]
    pub server_time: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct EventsResponse {
    #[serde(default)]
    pub accepted: u64,
    #[serde(default)]
    pub rejected: u64,
    /// Optional: ids the server rejected, if it reports them.
    #[serde(default, alias = "rejected_event_ids")]
    pub rejected_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ScreenshotResponse {
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub skipped: Option<String>,
}

fn string_or_number<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

fn string_or_number_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s),
        Some(other) => Some(other.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_request_serialises_to_action_only() {
        let s = serde_json::to_string(&Request::Policy {}).unwrap();
        assert_eq!(s, r#"{"action":"policy"}"#);
    }

    #[test]
    fn heartbeat_matches_brief() {
        let r = Request::SessionHeartbeat {
            session_id: "6a2d".into(),
            state: "active".into(),
            active_seconds_delta: 30,
            idle_seconds_delta: 0,
            break_seconds_delta: 0,
        };
        let v: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(v["action"], "session_heartbeat");
        assert_eq!(v["active_seconds_delta"], 30);
    }

    #[test]
    fn session_start_omits_started_at_when_live() {
        let r = Request::SessionStart { work_location: "office".into(), started_at: None };
        assert_eq!(serde_json::to_string(&r).unwrap(), r#"{"action":"session_start","work_location":"office"}"#);
    }

    #[test]
    fn brief_policy_example_parses() {
        let p: Policy = serde_json::from_str(
            r#"{ "monitoring_enabled": true, "screenshots_enabled": true,
  "screenshot_interval_seconds": 120, "idle_threshold_seconds": 300,
  "heartbeat_interval_seconds": 30, "event_batch_seconds": 60,
  "timezone": "Australia/Sydney", "working_hours": [],
  "excluded_applications": ["1Password"], "excluded_domains": ["netbank.com.au"],
  "require_policy_acknowledgement": true, "policy_version": "1",
  "policy_text": "..." }"#,
        )
        .unwrap();
        assert_eq!(p.excluded_applications, vec!["1Password"]);
        assert_eq!(p.policy_version, "1");
        let p2: Policy = serde_json::from_str(r#"{"policy_version": 3}"#).unwrap();
        assert_eq!(p2.policy_version, "3");
        assert!(p2.monitoring_enabled);
    }
}
