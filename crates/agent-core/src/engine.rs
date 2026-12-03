//! The agent state machine. It is driven by a 1-second `tick` with a foreground `Sample`, plus
//! commands from the tray (clock on/off, breaks) and the OS (sleep, shutdown).
//!
//! Time is always passed in (`now` = local wall-clock time), so tests can run hours of activity
//! in milliseconds. Server time = local time + `offset_ms`, learned from every reply.

use crate::api::{self, EnrollResponse, EventsResponse, HeartbeatResponse, Policy, Request, ScreenshotResponse, SessionStartResponse};
use crate::domain::{self, DomainInfo};
use crate::policy::{is_app_excluded, WorkingHours};
use crate::segments::{Accumulator, ActivityKey, Observation, Segment};
use crate::store::{Dropped, SessionRow, Store, StoredEvent, StoredShot};
use crate::transport::{ApiError, Reply, Transport};
use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

pub const BACKOFF_SECS: [i64; 5] = [5, 15, 45, 300, 900];
pub const MAX_EVENTS_PER_REQUEST: usize = 500;
pub const MAX_SCREENSHOT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ATTEMPTS: i64 = 5;
const POLICY_REFRESH_SECS: i64 = 3600;
const LATE_THRESHOLD_SECS: i64 = 60;
const RESUME_WINDOW_SECS: i64 = 600;
const DEFAULT_WORK_LOCATION: &str = "office";

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// "windows" or "macos".
    pub platform: String,
    pub device_name: String,
    pub os_version: String,
    pub agent_version: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Foreground {
    pub app_name: String,
    pub app_identifier: String,
    /// Already reduced from the address bar; the raw value never reaches the engine.
    pub domain: Option<DomainInfo>,
    /// A browser whose current site can't be confirmed right now (e.g. the employee is typing
    /// in the address bar). Activity is recorded as the browser only and no screenshot is taken,
    /// because an excluded site can't be ruled out.
    pub domain_uncertain: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    pub foreground: Option<Foreground>,
    pub idle_seconds: u64,
    /// Lock screen, sign-in screen, or a UAC / secure desktop is showing.
    pub locked: bool,
}

pub struct CapturedImage {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// What the agent needs from the operating system besides sampling.
pub trait Platform: Send {
    fn capture_screenshot(&mut self) -> anyhow::Result<CapturedImage>;
    fn notify(&mut self, title: &str, body: &str);
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrayState {
    NotEnrolled,
    Revoked,
    ClockedOff,
    Monitoring,
    Idle,
    PausedBreak,
    PausedOutsideHours,
    PausedByAdmin,
    AwaitingPolicy,
    Offline(i64),
    Error(String),
}

impl TrayState {
    pub fn label(&self) -> String {
        match self {
            TrayState::NotEnrolled => "Not set up - enrolment needed".into(),
            TrayState::Revoked => "Error - device removed, please re-enrol".into(),
            TrayState::ClockedOff => "Clocked off".into(),
            TrayState::Monitoring => "Monitoring".into(),
            TrayState::Idle => "Monitoring (idle)".into(),
            TrayState::PausedBreak => "Paused - break".into(),
            TrayState::PausedOutsideHours => "Paused - outside working hours".into(),
            TrayState::PausedByAdmin => "Paused by administrator".into(),
            TrayState::AwaitingPolicy => "Waiting for you to accept the monitoring policy".into(),
            TrayState::Offline(n) => format!("Offline ({n} queued)"),
            TrayState::Error(m) => format!("Error - {m}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    Enroll,
    Policy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub tray: TrayState,
    pub enrolled: bool,
    pub clocked_on: bool,
    pub on_break: bool,
    pub employee_name: Option<String>,
    pub queued: i64,
    pub prompt: Option<Prompt>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClockOnResult {
    Started,
    AlreadyOn,
    NeedsAcknowledgement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Active,
    Idle,
    Break,
}

impl SessionState {
    fn wire(self) -> &'static str {
        match self {
            SessionState::Active => "active",
            SessionState::Idle => "idle",
            SessionState::Break => "break",
        }
    }
}

/// Persisted (encrypted) between runs. Never holds the device token.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub device_id: Option<String>,
    pub employee_name: Option<String>,
    pub device_name: Option<String>,
    pub cached_policy: Option<Policy>,
    pub acked_policy_version: Option<String>,
    pub open_session: Option<String>,
    pub on_break: bool,
    pub work_location: Option<String>,
    pub last_alive: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Clone, Copy)]
struct Deltas {
    active: u64,
    idle: u64,
    brk: u64,
}

impl Deltas {
    fn is_zero(&self) -> bool {
        self.active + self.idle + self.brk == 0
    }
}

pub struct Agent<T: Transport, P: Platform> {
    transport: T,
    platform: P,
    store: Store,
    info: DeviceInfo,
    token: Option<String>,
    settings: Settings,
    policy: Option<Policy>,
    hours: WorkingHours,
    offset_ms: Option<i64>,

    current: Option<String>,
    on_break: bool,
    state: SessionState,
    pending: Deltas,
    pending_owner: Option<String>,
    acc: Accumulator,
    last_sample: Sample,

    next_heartbeat: Option<DateTime<Utc>>,
    next_batch: Option<DateTime<Utc>>,
    next_shot: Option<DateTime<Utc>>,
    next_policy: Option<DateTime<Utc>>,
    next_flush: Option<DateTime<Utc>>,
    next_alive_save: Option<DateTime<Utc>>,
    backoff_step: usize,

    offline: bool,
    revoked: bool,
    paused_by_policy: bool,
    pending_clock_on: Option<String>,
    suspended: bool,
    resume_pending: bool,
    warning: Option<String>,
    last_error: Option<String>,
}

impl<T: Transport, P: Platform> Agent<T, P> {
    pub fn new(transport: T, platform: P, store: Store, info: DeviceInfo, token: Option<String>) -> Self {
        let settings: Settings = store.get_json("settings").ok().flatten().unwrap_or_default();
        let policy = settings.cached_policy.clone();
        let hours = policy
            .as_ref()
            .map(|p| WorkingHours::parse(&p.working_hours, &p.timezone))
            .unwrap_or_else(|| WorkingHours::parse(&[], "UTC"));
        Self {
            transport,
            platform,
            store,
            info,
            token,
            settings,
            policy,
            hours,
            offset_ms: None,
            current: None,
            on_break: false,
            state: SessionState::Active,
            pending: Deltas::default(),
            pending_owner: None,
            acc: Accumulator::new(),
            last_sample: Sample::default(),
            next_heartbeat: None,
            next_batch: None,
            next_shot: None,
            next_policy: None,
            next_flush: None,
            next_alive_save: None,
            backoff_step: 0,
            offline: false,
            revoked: false,
            paused_by_policy: false,
            pending_clock_on: None,
            suspended: false,
            resume_pending: false,
            warning: None,
            last_error: None,
        }
    }

    // ---------------------------------------------------------------- public queries

    pub fn is_enrolled(&self) -> bool {
        self.token.is_some()
    }

    pub fn is_clocked_on(&self) -> bool {
        self.current.is_some()
    }

    pub fn policy(&self) -> Option<&Policy> {
        self.policy.as_ref()
    }

    pub fn device_name(&self) -> Option<&str> {
        self.settings.device_name.as_deref()
    }

    pub fn server_offset_ms(&self) -> Option<i64> {
        self.offset_ms
    }

    pub fn status(&self) -> Status {
        let queued = self.store.queued_total();
        let open = self.hours.is_open(self.server_now(Utc::now()));
        let tray = if self.token.is_none() {
            if self.revoked {
                TrayState::Revoked
            } else {
                TrayState::NotEnrolled
            }
        } else if let Some(e) = &self.last_error {
            TrayState::Error(e.clone())
        } else if self.offline {
            TrayState::Offline(queued)
        } else if self.current.is_none() {
            if self.paused_by_policy || self.policy.as_ref().map(|p| !p.monitoring_enabled).unwrap_or(false) {
                TrayState::PausedByAdmin
            } else if self.pending_clock_on.is_some() {
                TrayState::AwaitingPolicy
            } else {
                TrayState::ClockedOff
            }
        } else if self.on_break {
            TrayState::PausedBreak
        } else if self.needs_ack() {
            TrayState::AwaitingPolicy
        } else if !open {
            TrayState::PausedOutsideHours
        } else if self.state == SessionState::Idle {
            TrayState::Idle
        } else {
            TrayState::Monitoring
        };
        let prompt = if self.token.is_none() {
            Some(Prompt::Enroll)
        } else if self.pending_clock_on.is_some() || (self.current.is_some() && self.needs_ack()) {
            Some(Prompt::Policy)
        } else {
            None
        };
        Status {
            tray,
            enrolled: self.token.is_some(),
            clocked_on: self.current.is_some(),
            on_break: self.on_break,
            employee_name: self.settings.employee_name.clone(),
            queued,
            prompt,
            warning: self.warning.clone(),
        }
    }

    pub fn take_warning(&mut self) -> Option<String> {
        self.warning.take()
    }

    // ---------------------------------------------------------------- time

    fn server_now(&self, local: DateTime<Utc>) -> DateTime<Utc> {
        local + Duration::milliseconds(self.offset_ms.unwrap_or(0))
    }

    fn fix(&self, local: DateTime<Utc>, stored_offset: Option<i64>) -> DateTime<Utc> {
        local + Duration::milliseconds(stored_offset.or(self.offset_ms).unwrap_or(0))
    }

    fn learn_offset(&mut self, reply: &Reply, server_time: Option<DateTime<Utc>>) {
        let mid = reply.sent_local + (reply.received_local - reply.sent_local) / 2;
        if let Some(st) = server_time {
            self.offset_ms = Some((st - mid).num_milliseconds());
        } else if let Some(d) = reply.server_date {
            // HTTP Date has 1-second resolution: only use it until a precise value arrives, or
            // when it disagrees by more than 2 seconds.
            let o = (d - mid).num_milliseconds();
            if self.offset_ms.map(|cur| (cur - o).abs() > 2000).unwrap_or(true) {
                self.offset_ms = Some(o);
            }
        }
    }

    async fn call(&mut self, req: Request) -> Result<Reply, ApiError> {
        let reply = self.transport.call(self.token.as_deref(), &req).await?;
        self.learn_offset(&reply, None);
        Ok(reply)
    }

    // ---------------------------------------------------------------- persistence helpers

    fn save_settings(&mut self) {
        self.settings.cached_policy = self.policy.clone();
        if let Err(e) = self.store.put_json("settings", &self.settings) {
            log::error!("could not save settings: {e}");
        }
    }

    fn store_segments(&mut self, segs: Vec<Segment>, now: DateTime<Utc>) {
        let Some(local) = self.current.clone() else { return };
        if segs.is_empty() {
            return;
        }
        let events: Vec<StoredEvent> = segs
            .into_iter()
            .map(|s| StoredEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                kind: s.key.kind,
                app_name: s.key.app_name,
                app_identifier: s.key.app_identifier,
                domain: s.key.domain,
                duration_seconds: s.duration_seconds,
                occurred_local: s.started_local,
                offset_ms: self.offset_ms,
            })
            .collect();
        if let Err(e) = self.store.push_events(&local, &events, now) {
            log::error!("could not queue {} events: {e}", events.len());
        }
    }

    fn note_dropped(&mut self, d: Dropped) {
        if d.events + d.screenshots > 0 {
            log::warn!("offline queue full: dropped {} events and {} screenshots", d.events, d.screenshots);
            self.warning = Some(format!(
                "Offline storage was full, so the oldest {} activity records and {} screenshots were removed.",
                d.events, d.screenshots
            ));
        }
    }

    // ---------------------------------------------------------------- startup

    /// Call once after construction: pulls the policy and recovers a session left open by a crash
    /// or by quitting without clocking off.
    pub async fn start(&mut self, now: DateTime<Utc>) {
        if self.token.is_some() {
            let _ = self.refresh_policy(now).await;
        }
        if let Some(local) = self.settings.open_session.clone() {
            let alive = self.settings.last_alive.unwrap_or(now);
            let exists = self.store.session(&local).ok().flatten().map(|s| s.ended_local.is_none()).unwrap_or(false);
            if exists && (now - alive).num_seconds() <= RESUME_WINDOW_SECS && self.token.is_some() {
                log::info!("resuming the session that was open before the agent restarted");
                self.current = Some(local.clone());
                self.pending_owner = Some(local);
                self.on_break = self.settings.on_break;
                self.state = if self.on_break { SessionState::Break } else { SessionState::Active };
                self.arm_session_timers(now);
            } else {
                log::info!("closing a session left open since {alive}");
                let _ = self.store.end_session(&local, alive, self.offset_ms, "error");
                self.settings.open_session = None;
                self.settings.on_break = false;
                self.save_settings();
            }
        }
        if self.store.queued_total() > 0 || self.store.sessions().map(|s| !s.is_empty()).unwrap_or(false) {
            self.next_flush = Some(now);
        }
    }

    // ---------------------------------------------------------------- enrolment

    pub async fn enroll(&mut self, code: &str, device_name: &str, now: DateTime<Utc>) -> Result<String, String> {
        let code = code.trim().to_ascii_uppercase();
        if code.is_empty() {
            return Err("Enter the enrolment code your administrator gave you.".into());
        }
        let device_name = if device_name.trim().is_empty() { self.info.device_name.clone() } else { device_name.trim().to_string() };
        let req = Request::Enroll {
            enrollment_code: code,
            device_name: device_name.clone(),
            platform: self.info.platform.clone(),
            os_version: self.info.os_version.clone(),
            agent_version: self.info.agent_version.clone(),
        };
        let saved_token = self.token.take();
        let result = self.call(req).await;
        match result {
            Ok(reply) => {
                let r: EnrollResponse = serde_json::from_value(reply.body)
                    .map_err(|_| "Nifty Hub sent an unexpected reply. Please try again.".to_string())?;
                self.token = Some(r.device_token.clone());
                self.revoked = false;
                self.last_error = None;
                self.settings.device_id = r.device_id;
                self.settings.employee_name = r.employee_name;
                self.settings.device_name = Some(device_name);
                self.settings.acked_policy_version = None;
                self.save_settings();
                let _ = self.refresh_policy(now).await;
                log::info!("device enrolled");
                Ok(r.device_token)
            }
            Err(e) => {
                self.token = saved_token;
                Err(match e {
                    ApiError::Unauthorized(m) => format!(
                        "That code didn't work ({m}). Each code works once and expires after 24 hours. Ask your administrator for a new one."
                    ),
                    ApiError::Client(_, m) => format!("Nifty Hub didn't accept that: {m}"),
                    ApiError::Network(_) => "Couldn't reach Nifty Hub. Check your internet connection and try again.".into(),
                    ApiError::Server(..) => "Nifty Hub had a problem. Please try again in a minute.".into(),
                })
            }
        }
    }

    fn handle_revoked(&mut self, now: DateTime<Utc>) {
        log::warn!("device token rejected (401): stopping sync until re-enrolment");
        if let Some(local) = self.current.take() {
            let segs = self.acc.finish();
            self.current = Some(local.clone());
            self.store_segments(segs, now);
            self.current = None;
            let _ = self.store.end_session(&local, now, self.offset_ms, "error");
        }
        self.token = None;
        self.revoked = true;
        self.offline = false;
        self.on_break = false;
        self.pending = Deltas::default();
        self.pending_clock_on = None;
        self.next_flush = None;
        self.settings.open_session = None;
        self.settings.device_id = None;
        self.settings.employee_name = None;
        self.save_settings();
        self.platform.notify(
            "Nifty Hub Workforce needs to be set up again",
            "This computer was removed from Nifty Hub. Ask your administrator for a new enrolment code.",
        );
    }

    // ---------------------------------------------------------------- policy

    fn needs_ack(&self) -> bool {
        match &self.policy {
            Some(p) => {
                p.require_policy_acknowledgement
                    && p.acknowledged != Some(true)
                    && self.settings.acked_policy_version.as_deref() != Some(p.policy_version.as_str())
            }
            None => false,
        }
    }

    pub async fn refresh_policy(&mut self, now: DateTime<Utc>) -> Result<(), ApiError> {
        if self.token.is_none() {
            return Ok(());
        }
        match self.call(Request::Policy {}).await {
            Ok(reply) => {
                match serde_json::from_value::<Policy>(reply.body) {
                    Ok(p) => self.apply_policy(p),
                    Err(e) => log::error!("policy reply could not be read: {e}"),
                }
                self.next_policy = Some(now + Duration::seconds(POLICY_REFRESH_SECS));
                Ok(())
            }
            Err(e) => {
                if let ApiError::Unauthorized(_) = e {
                    self.handle_revoked(now);
                } else {
                    self.next_policy = Some(now + Duration::seconds(300));
                }
                Err(e)
            }
        }
    }

    fn apply_policy(&mut self, p: Policy) {
        let hours = WorkingHours::parse(&p.working_hours, &p.timezone);
        if hours.unparsed > 0 {
            log::warn!("{} working_hours entries were not understood and are ignored", hours.unparsed);
        }
        self.hours = hours;
        self.policy = Some(p);
        self.save_settings();
    }

    pub fn policy_text(&self) -> Option<(String, String)> {
        self.policy.as_ref().map(|p| (p.policy_version.clone(), p.policy_text.clone()))
    }

    pub async fn accept_policy(&mut self, now: DateTime<Utc>) -> Result<(), String> {
        let Some(version) = self.policy.as_ref().map(|p| p.policy_version.clone()) else {
            return Err("No policy loaded yet.".into());
        };
        match self.call(Request::Acknowledge { policy_version: version.clone(), method: "desktop_agent".into() }).await {
            Ok(_) | Err(ApiError::Client(..)) => {
                self.settings.acked_policy_version = Some(version);
                self.save_settings();
                if let Some(loc) = self.pending_clock_on.take() {
                    self.start_session(now, loc).await;
                }
                Ok(())
            }
            Err(ApiError::Unauthorized(_)) => {
                self.handle_revoked(now);
                Err("This computer is no longer enrolled.".into())
            }
            Err(_) => Err("Couldn't reach Nifty Hub to record your acceptance. Check your connection and try again.".into()),
        }
    }

    pub fn decline_policy(&mut self) {
        self.pending_clock_on = None;
    }

    // ---------------------------------------------------------------- clocking

    pub async fn clock_on(&mut self, now: DateTime<Utc>, work_location: Option<String>) -> Result<ClockOnResult, String> {
        if self.token.is_none() {
            return Err("This computer isn't enrolled yet.".into());
        }
        if self.current.is_some() {
            return Ok(ClockOnResult::AlreadyOn);
        }
        let _ = self.refresh_policy(now).await;
        if self.token.is_none() {
            return Err("This computer is no longer enrolled.".into());
        }
        let Some(p) = self.policy.clone() else {
            return Err("Couldn't reach Nifty Hub to load the monitoring policy. Check your connection and try again.".into());
        };
        if !p.monitoring_enabled {
            return Err("Monitoring is paused by your administrator.".into());
        }
        let loc = work_location.or_else(|| self.settings.work_location.clone()).unwrap_or_else(|| DEFAULT_WORK_LOCATION.into());
        if self.needs_ack() {
            self.pending_clock_on = Some(loc);
            return Ok(ClockOnResult::NeedsAcknowledgement);
        }
        self.start_session(now, loc).await;
        Ok(ClockOnResult::Started)
    }

    fn arm_session_timers(&mut self, now: DateTime<Utc>) {
        let p = self.policy.clone().unwrap_or_else(|| serde_json::from_str("{}").expect("default policy"));
        self.next_heartbeat = Some(now + Duration::seconds(p.heartbeat_interval() as i64));
        self.next_batch = Some(now + Duration::seconds(p.batch_interval() as i64));
        self.next_shot = Some(now + Duration::seconds(p.screenshot_interval() as i64));
    }

    async fn start_session(&mut self, now: DateTime<Utc>, work_location: String) {
        let local = uuid::Uuid::new_v4().to_string();
        let row = SessionRow {
            local_id: local.clone(),
            server_id: None,
            work_location: work_location.clone(),
            started_local: now,
            start_offset_ms: self.offset_ms,
            ended_local: None,
            end_offset_ms: None,
            end_reason: None,
            end_sent: false,
        };
        if let Err(e) = self.store.insert_session(&row) {
            log::error!("could not record clock-on: {e}");
            self.last_error = Some("local storage failed".into());
            return;
        }
        self.current = Some(local.clone());
        self.pending_owner = Some(local.clone());
        self.pending = Deltas::default();
        self.acc = Accumulator::new();
        self.on_break = false;
        self.state = SessionState::Active;
        self.paused_by_policy = false;
        self.settings.open_session = Some(local);
        self.settings.on_break = false;
        self.settings.work_location = Some(work_location);
        self.settings.last_alive = Some(now);
        self.save_settings();
        self.arm_session_timers(now);
        log::info!("clocked on");
        self.flush(now).await;
    }

    pub async fn clock_off(&mut self, now: DateTime<Utc>, reason: &str) {
        let Some(local) = self.current.clone() else { return };
        let segs = self.acc.finish();
        self.store_segments(segs, now);
        if let Err(e) = self.store.end_session(&local, now, self.offset_ms, reason) {
            log::error!("could not record clock-off: {e}");
        }
        self.current = None;
        self.on_break = false;
        self.state = SessionState::Active;
        self.next_heartbeat = None;
        self.next_batch = None;
        self.next_shot = None;
        self.settings.open_session = None;
        self.settings.on_break = false;
        self.save_settings();
        log::info!("clocked off ({reason})");
        self.backoff_step = 0;
        self.flush(now).await;
    }

    pub async fn start_break(&mut self, now: DateTime<Utc>) {
        if self.current.is_none() || self.on_break {
            return;
        }
        let segs = self.acc.finish();
        self.store_segments(segs, now);
        self.on_break = true;
        self.state = SessionState::Break;
        self.settings.on_break = true;
        self.save_settings();
        self.next_heartbeat = Some(now);
    }

    pub async fn end_break(&mut self, now: DateTime<Utc>) {
        if self.current.is_none() || !self.on_break {
            return;
        }
        self.on_break = false;
        self.state = SessionState::Active;
        self.settings.on_break = false;
        self.save_settings();
        self.next_heartbeat = Some(now);
    }

    // ---------------------------------------------------------------- OS events

    /// The machine is about to sleep. Clocks off; clocks back on after the next unlock.
    pub async fn on_suspend(&mut self, now: DateTime<Utc>) {
        self.suspended = true;
        if self.current.is_some() {
            self.resume_pending = true;
            self.clock_off(now, "sleep").await;
        }
    }

    pub fn on_resume(&mut self) {
        self.suspended = false;
    }

    /// Shutdown or sign-out. Clocks off; there is no automatic clock-on at the next sign-in.
    pub async fn on_os_session_end(&mut self, now: DateTime<Utc>) {
        self.resume_pending = false;
        self.clock_off(now, "shutdown").await;
    }

    // ---------------------------------------------------------------- the 1-second tick

    pub async fn tick(&mut self, now: DateTime<Utc>, dt: u64, sample: Sample) {
        self.last_sample = sample.clone();
        if self.next_alive_save.map(|t| now >= t).unwrap_or(true) {
            self.settings.last_alive = Some(now);
            self.save_settings();
            self.next_alive_save = Some(now + Duration::seconds(60));
        }
        if self.token.is_none() {
            return;
        }
        if self.next_policy.map(|t| now >= t).unwrap_or(false) {
            let _ = self.refresh_policy(now).await;
            if self.token.is_none() {
                return;
            }
        }

        let enabled = self.policy.as_ref().map(|p| p.monitoring_enabled).unwrap_or(false);
        if self.current.is_some() && !enabled && self.policy.is_some() {
            self.paused_by_policy = true;
            self.clock_off(now, "policy_paused").await;
        } else if self.current.is_none() && enabled && self.paused_by_policy {
            self.paused_by_policy = false;
            let loc = self.settings.work_location.clone();
            let _ = self.clock_on(now, loc).await;
        }

        if self.resume_pending && !self.suspended && !sample.locked && self.current.is_none() {
            self.resume_pending = false;
            let loc = self.settings.work_location.clone();
            let _ = self.clock_on(now, loc).await;
        }

        if self.current.is_some() {
            self.collect(now, dt, &sample).await;
        }

        if self.next_flush.map(|t| now >= t).unwrap_or(false) {
            self.flush(now).await;
        } else if self.next_flush.is_none() && !self.offline && self.store.queued_total() > 0 {
            let every = self.policy.as_ref().map(|p| p.batch_interval()).unwrap_or(60) as i64;
            self.next_flush = Some(now + Duration::seconds(every));
        }
    }

    async fn collect(&mut self, now: DateTime<Utc>, dt: u64, sample: &Sample) {
        let Some(p) = self.policy.clone() else { return };
        let mut segs = Vec::new();
        // A long gap between ticks (sleep, hang) must not be credited to the last app.
        let dt = if dt > 5 {
            segs.extend(self.acc.finish());
            1
        } else {
            dt
        };
        let open = self.hours.is_open(self.server_now(now));
        let acked = !self.needs_ack();

        let obs = if self.on_break {
            self.state = SessionState::Break;
            self.pending.brk += dt;
            Observation::Nothing
        } else if !open || !acked {
            Observation::Nothing
        } else if sample.locked || sample.idle_seconds >= p.idle_threshold() {
            self.state = SessionState::Idle;
            self.pending.idle += dt;
            Observation::Idle
        } else {
            self.state = SessionState::Active;
            self.pending.active += dt;
            match &sample.foreground {
                Some(fg) if !self.excluded(fg, &p) => {
                    Observation::Active(ActivityKey::app(&fg.app_name, &fg.app_identifier, fg.domain.as_ref().map(|d| d.registrable.as_str())))
                }
                _ => Observation::Nothing,
            }
        };
        segs.extend(self.acc.observe(now, dt, obs));
        self.store_segments(segs, now);

        if self.next_heartbeat.map(|t| now >= t).unwrap_or(false) {
            self.next_heartbeat = Some(now + Duration::seconds(p.heartbeat_interval() as i64));
            self.send_heartbeat(now).await;
        }
        if self.current.is_none() {
            return; // a 401 during the heartbeat ends everything
        }
        if self.next_batch.map(|t| now >= t).unwrap_or(false) {
            self.next_batch = Some(now + Duration::seconds(p.batch_interval() as i64));
            let segs = self.acc.cut(now);
            self.store_segments(segs, now);
            if self.backoff_step == 0 {
                self.next_flush = Some(now);
            }
        }
        if self.next_shot.map(|t| now >= t).unwrap_or(false) {
            self.next_shot = Some(now + Duration::seconds(p.screenshot_interval() as i64));
            if self.screenshot_allowed(sample, &p, open, acked) {
                self.capture(now, sample);
            }
        }
    }

    fn excluded(&self, fg: &Foreground, p: &Policy) -> bool {
        is_app_excluded(&fg.app_name, &fg.app_identifier, &p.excluded_applications)
            || fg.domain.as_ref().map(|d| domain::is_excluded(d, &p.excluded_domains)).unwrap_or(false)
    }

    fn screenshot_allowed(&self, sample: &Sample, p: &Policy, open: bool, acked: bool) -> bool {
        self.current.is_some()
            && !self.on_break
            && self.state == SessionState::Active
            && p.monitoring_enabled
            && p.screenshots_enabled
            && open
            && acked
            && !sample.locked
            && sample.foreground.as_ref().map(|fg| !fg.domain_uncertain && !self.excluded(fg, p)).unwrap_or(false)
    }

    fn capture(&mut self, now: DateTime<Utc>, sample: &Sample) {
        let Some(local) = self.current.clone() else { return };
        let img = match self.platform.capture_screenshot() {
            Ok(i) => i,
            Err(e) => {
                log::warn!("screen capture failed: {e}");
                return;
            }
        };
        if img.jpeg.is_empty() || img.jpeg.len() > MAX_SCREENSHOT_BYTES {
            log::warn!("screenshot discarded: {} bytes is outside the allowed size", img.jpeg.len());
            return;
        }
        let shot = StoredShot {
            screenshot_id: uuid::Uuid::new_v4().to_string(),
            captured_local: now,
            offset_ms: self.offset_ms,
            app_name: sample.foreground.as_ref().map(|f| f.app_name.clone()).unwrap_or_default(),
            width: img.width,
            height: img.height,
            jpeg_base64: base64::engine::general_purpose::STANDARD.encode(&img.jpeg),
        };
        self.platform.notify("Screenshot taken", "Nifty Hub Workforce just captured your screen.");
        match self.store.push_screenshot(&local, &shot, now) {
            Ok(()) => {
                if let Ok(d) = self.store.enforce_caps(now) {
                    self.note_dropped(d);
                }
                if self.backoff_step == 0 {
                    self.next_flush = Some(now);
                }
            }
            Err(e) => log::error!("could not queue screenshot: {e}"),
        }
    }

    async fn send_heartbeat(&mut self, now: DateTime<Utc>) {
        let Some(local) = self.current.clone() else { return };
        let server_id = self.store.session(&local).ok().flatten().and_then(|s| s.server_id);
        let Some(sid) = server_id else {
            // Clocked on while offline: the session must reach the server first.
            if self.backoff_step == 0 {
                self.next_flush = Some(now);
            }
            return;
        };
        let d = self.pending;
        let req = Request::SessionHeartbeat {
            session_id: sid,
            state: self.state.wire().into(),
            active_seconds_delta: d.active,
            idle_seconds_delta: d.idle,
            break_seconds_delta: d.brk,
        };
        match self.transport.call(self.token.as_deref(), &req).await {
            Ok(reply) => {
                let hb: HeartbeatResponse = serde_json::from_value(reply.body.clone()).unwrap_or_default();
                self.learn_offset(&reply, hb.server_time);
                self.pending = Deltas::default();
                if self.offline {
                    self.offline = false;
                    self.backoff_step = 0;
                    self.next_flush = Some(now);
                }
            }
            Err(ApiError::Unauthorized(_)) => self.handle_revoked(now),
            Err(ApiError::Client(c, m)) => {
                log::warn!("heartbeat rejected ({c}): {m}");
                self.pending = Deltas::default();
            }
            Err(e) => {
                log::info!("heartbeat failed, will retry: {e}");
                self.go_offline(now);
            }
        }
    }

    fn go_offline(&mut self, now: DateTime<Utc>) {
        if !self.offline || self.next_flush.is_none() {
            let wait = BACKOFF_SECS[self.backoff_step.min(BACKOFF_SECS.len() - 1)];
            self.next_flush = Some(now + Duration::seconds(wait));
            self.backoff_step = (self.backoff_step + 1).min(BACKOFF_SECS.len() - 1);
        }
        self.offline = true;
    }

    // ---------------------------------------------------------------- uploading

    /// Delivers everything queued, oldest session first: start, events, screenshots, end.
    pub async fn flush(&mut self, now: DateTime<Utc>) {
        if self.token.is_none() {
            return;
        }
        match self.flush_inner(now).await {
            Ok(()) => {
                self.offline = false;
                self.backoff_step = 0;
                self.next_flush = None;
            }
            Err(ApiError::Unauthorized(_)) => self.handle_revoked(now),
            Err(e) => {
                log::info!("upload paused, will retry: {e}");
                self.next_flush = None;
                self.go_offline(now);
            }
        }
        match self.store.enforce_caps(now) {
            Ok(d) => self.note_dropped(d),
            Err(e) => log::error!("could not enforce queue caps: {e}"),
        }
    }

    async fn flush_inner(&mut self, now: DateTime<Utc>) -> Result<(), ApiError> {
        let sessions = self.store.sessions().map_err(|e| ApiError::Server(0, e.to_string()))?;
        for s in sessions {
            let sid = match s.server_id.clone() {
                Some(id) => id,
                None => {
                    let started = self.fix(s.started_local, s.start_offset_ms);
                    let late = (now - s.started_local).num_seconds() > LATE_THRESHOLD_SECS;
                    let req = Request::SessionStart { work_location: s.work_location.clone(), started_at: late.then(|| api::ts(started)) };
                    match self.call(req).await {
                        Ok(reply) => match serde_json::from_value::<SessionStartResponse>(reply.body) {
                            Ok(r) => {
                                if r.resumed {
                                    log::info!("server resumed an already-open session");
                                }
                                let _ = self.store.set_server_id(&s.local_id, &r.session_id);
                                r.session_id
                            }
                            Err(_) => return Err(ApiError::Server(200, "session_start reply had no session_id".into())),
                        },
                        Err(ApiError::Client(c, m)) => {
                            let d = self.store.drop_session(&s.local_id).unwrap_or_default();
                            log::warn!("session_start rejected ({c}): {m}; dropped {} events, {} screenshots", d.events, d.screenshots);
                            if self.current.as_deref() == Some(s.local_id.as_str()) {
                                self.current = None;
                                self.settings.open_session = None;
                                self.save_settings();
                            }
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
            };

            self.flush_events(&s.local_id, &sid).await?;
            self.flush_screenshots(&s.local_id, &sid).await?;

            if let (Some(ended), false) = (s.ended_local, s.end_sent) {
                if self.pending_owner.as_deref() == Some(s.local_id.as_str()) && !self.pending.is_zero() {
                    let d = self.pending;
                    let req = Request::SessionHeartbeat {
                        session_id: sid.clone(),
                        state: "active".into(),
                        active_seconds_delta: d.active,
                        idle_seconds_delta: d.idle,
                        break_seconds_delta: d.brk,
                    };
                    match self.call(req).await {
                        Ok(_) | Err(ApiError::Client(..)) => self.pending = Deltas::default(),
                        Err(e) => return Err(e),
                    }
                }
                let late = (now - ended).num_seconds() > LATE_THRESHOLD_SECS;
                let req = Request::SessionEnd {
                    session_id: sid.clone(),
                    reason: s.end_reason.clone().unwrap_or_else(|| "clock_out".into()),
                    ended_at: late.then(|| api::ts(self.fix(ended, s.end_offset_ms))),
                };
                match self.call(req).await {
                    Ok(_) => {}
                    Err(ApiError::Client(c, m)) => log::warn!("session_end rejected ({c}): {m}"),
                    Err(e) => return Err(e),
                }
                let _ = self.store.mark_end_sent(&s.local_id);
                if self.pending_owner.as_deref() == Some(s.local_id.as_str()) {
                    self.pending_owner = None;
                }
            }
        }
        let _ = self.store.prune_sessions();
        Ok(())
    }

    async fn flush_events(&mut self, local: &str, sid: &str) -> Result<(), ApiError> {
        loop {
            let batch = self.store.events_for(local, MAX_EVENTS_PER_REQUEST).map_err(|e| ApiError::Server(0, e.to_string()))?;
            if batch.is_empty() {
                return Ok(());
            }
            let events: Vec<api::Event> = batch
                .iter()
                .map(|q| api::Event {
                    event_id: q.ev.event_id.clone(),
                    occurred_at: api::ts(self.fix(q.ev.occurred_local, q.ev.offset_ms)),
                    kind: q.ev.kind,
                    app_name: q.ev.app_name.clone(),
                    app_identifier: q.ev.app_identifier.clone(),
                    domain: q.ev.domain.clone(),
                    duration_seconds: q.ev.duration_seconds,
                })
                .collect();
            let seqs: Vec<i64> = batch.iter().map(|q| q.seq).collect();
            match self.call(Request::Events { session_id: sid.to_string(), events }).await {
                Ok(reply) => {
                    let r: EventsResponse = serde_json::from_value(reply.body).unwrap_or_default();
                    if r.rejected == 0 {
                        let _ = self.store.delete_events(&seqs);
                        continue;
                    }
                    // Some were not accepted. The server de-duplicates by event_id, so resending
                    // accepted ones is harmless; give up on a row after MAX_ATTEMPTS tries.
                    let (keep, done): (Vec<_>, Vec<_>) = match &r.rejected_ids {
                        Some(ids) => batch.iter().partition(|q| ids.contains(&q.ev.event_id)),
                        None => (batch.iter().collect(), vec![]),
                    };
                    let done: Vec<i64> = done.iter().map(|q| q.seq).collect();
                    let _ = self.store.delete_events(&done);
                    let give_up: Vec<i64> = keep.iter().filter(|q| q.attempts + 1 >= MAX_ATTEMPTS).map(|q| q.seq).collect();
                    let retry: Vec<i64> = keep.iter().filter(|q| q.attempts + 1 < MAX_ATTEMPTS).map(|q| q.seq).collect();
                    if !give_up.is_empty() {
                        log::warn!("dropping {} events the server kept rejecting", give_up.len());
                        let _ = self.store.delete_events(&give_up);
                    }
                    let _ = self.store.bump_event_attempts(&retry);
                    return Ok(()); // try the rest at the next flush rather than spinning now
                }
                Err(ApiError::Client(c, m)) => {
                    log::warn!("events batch of {} rejected ({c}): {m}; dropped", seqs.len());
                    let _ = self.store.delete_events(&seqs);
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn flush_screenshots(&mut self, local: &str, sid: &str) -> Result<(), ApiError> {
        let shots = self.store.screenshots_for(local).map_err(|e| ApiError::Server(0, e.to_string()))?;
        for q in shots {
            let captured = self.fix(q.shot.captured_local, q.shot.offset_ms);
            let req = Request::Screenshot {
                session_id: sid.to_string(),
                screenshot_id: q.shot.screenshot_id.clone(),
                captured_at: api::ts(captured),
                app_name: q.shot.app_name.clone(),
                mime: "image/jpeg".into(),
                width: q.shot.width,
                height: q.shot.height,
                image_base64: q.shot.jpeg_base64.clone(),
            };
            match self.call(req).await {
                Ok(reply) => {
                    let r: ScreenshotResponse = serde_json::from_value(reply.body).unwrap_or_default();
                    if let Some(skip) = r.skipped {
                        log::info!("screenshot skipped by server: {skip}");
                    }
                    let _ = self.store.delete_screenshot(q.seq);
                }
                Err(ApiError::Client(c, m)) => {
                    log::warn!("screenshot rejected ({c}): {m}; dropped");
                    let _ = self.store.delete_screenshot(q.seq);
                }
                Err(e) => {
                    let _ = self.store.bump_screenshot_attempts(q.seq);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}
