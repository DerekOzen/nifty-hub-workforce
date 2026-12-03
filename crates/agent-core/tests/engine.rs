//! Drives the whole agent against an in-memory fake of the Nifty Hub endpoint, with simulated time.
//! Each test maps to an acceptance test in the build brief where noted.

use agent_core::api::{Event, EventKind, Request};
use agent_core::crypto::Cipher;
use agent_core::domain::parse_address;
use agent_core::store::Store;
use agent_core::transport::{ApiError, Reply, Transport};
use agent_core::{Agent, CapturedImage, ClockOnResult, DeviceInfo, Foreground, Platform, Prompt, Sample, TrayState};
use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------------ fake server

#[derive(Default)]
struct Sess {
    open: bool,
    started_at: Option<String>,
    events: BTreeMap<String, Event>,
    active: u64,
    idle: u64,
    brk: u64,
    screenshots: Vec<(String, String)>, // (captured_at, screenshot_id)
    end_reason: Option<String>,
    ended_at: Option<String>,
}

struct State {
    local_now: DateTime<Utc>,
    /// server time = local time + skew
    skew: Duration,
    online: bool,
    codes: Vec<String>,
    token: Option<String>,
    revoked: bool,
    policy: serde_json::Value,
    acks: Vec<String>,
    sessions: HashMap<String, Sess>,
    order: Vec<String>,
    calls: Vec<String>,
    reject_events_with_400: bool,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn new(start: DateTime<Utc>) -> Self {
        Fake(Arc::new(Mutex::new(State {
            local_now: start,
            skew: Duration::zero(),
            online: true,
            codes: vec!["WF-7K2M-QP4D".into()],
            token: None,
            revoked: false,
            policy: serde_json::json!({
                "monitoring_enabled": true, "screenshots_enabled": true,
                "screenshot_interval_seconds": 120, "idle_threshold_seconds": 300,
                "heartbeat_interval_seconds": 30, "event_batch_seconds": 60,
                "timezone": "Australia/Sydney", "working_hours": [],
                "excluded_applications": ["1Password"], "excluded_domains": ["netbank.com.au"],
                "require_policy_acknowledgement": false, "policy_version": "1", "policy_text": "Policy"
            }),
            acks: vec![],
            sessions: HashMap::new(),
            order: vec![],
            calls: vec![],
            reject_events_with_400: false,
        })))
    }
    fn s(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
    fn session(&self) -> (String, usize) {
        let s = self.s();
        (s.order.last().cloned().unwrap(), s.order.len())
    }
}

fn reply(st: &State, body: serde_json::Value) -> Result<Reply, ApiError> {
    let server = st.local_now + st.skew;
    Ok(Reply { body, server_date: Some(server), sent_local: st.local_now, received_local: st.local_now })
}

#[async_trait]
impl Transport for Fake {
    async fn call(&self, token: Option<&str>, req: &Request) -> Result<Reply, ApiError> {
        let mut st = self.s();
        st.calls.push(req.action().to_string());
        if !st.online {
            return Err(ApiError::Network("offline".into()));
        }
        let server_now = st.local_now + st.skew;
        if let Request::Enroll { enrollment_code, .. } = req {
            if let Some(i) = st.codes.iter().position(|c| c == enrollment_code) {
                st.codes.remove(i);
                st.token = Some("wfd_test".into());
                st.revoked = false;
                return reply(&st, serde_json::json!({"device_token": "wfd_test", "device_id": "dev1", "employee_name": "Jane Smith", "heartbeat_interval_seconds": 30}));
            }
            return Err(ApiError::Unauthorized("Invalid or expired enrollment code".into()));
        }
        if st.revoked || token.is_none() || token != st.token.as_deref() {
            return Err(ApiError::Unauthorized("Device revoked".into()));
        }
        match req {
            Request::Policy {} => {
                let p = st.policy.clone();
                reply(&st, p)
            }
            Request::Acknowledge { policy_version, .. } => {
                st.acks.push(policy_version.clone());
                reply(&st, serde_json::json!({"ok": true}))
            }
            Request::SessionStart { started_at, .. } => {
                if let Some(open) = st.order.iter().find(|id| st.sessions[*id].open).cloned() {
                    return reply(&st, serde_json::json!({"session_id": open, "state": "active", "resumed": true}));
                }
                let id = format!("S{}", st.order.len() + 1);
                let started = started_at.clone().unwrap_or_else(|| agent_core::api::ts(server_now));
                st.sessions.insert(id.clone(), Sess { open: true, started_at: Some(started.clone()), ..Default::default() });
                st.order.push(id.clone());
                reply(&st, serde_json::json!({"session_id": id, "state": "active", "started_at": started, "resumed": false}))
            }
            Request::SessionHeartbeat { session_id, active_seconds_delta, idle_seconds_delta, break_seconds_delta, .. } => {
                let s = st.sessions.get_mut(session_id).unwrap();
                s.active += active_seconds_delta;
                s.idle += idle_seconds_delta;
                s.brk += break_seconds_delta;
                reply(&st, serde_json::json!({"ok": true, "server_time": agent_core::api::ts(server_now)}))
            }
            Request::Events { session_id, events } => {
                if st.reject_events_with_400 {
                    return Err(ApiError::Client(400, "bad payload".into()));
                }
                let s = st.sessions.get_mut(session_id).unwrap();
                for e in events {
                    s.events.entry(e.event_id.clone()).or_insert_with(|| e.clone());
                }
                let n = events.len();
                reply(&st, serde_json::json!({"accepted": n, "rejected": 0}))
            }
            Request::Screenshot { session_id, captured_at, screenshot_id, .. } => {
                let s = st.sessions.get_mut(session_id).unwrap();
                s.screenshots.push((captured_at.clone(), screenshot_id.clone()));
                reply(&st, serde_json::json!({"ok": true, "id": "shot"}))
            }
            Request::SessionEnd { session_id, reason, ended_at } => {
                let s = st.sessions.get_mut(session_id).unwrap();
                s.open = false;
                s.end_reason = Some(reason.clone());
                s.ended_at = Some(ended_at.clone().unwrap_or_else(|| agent_core::api::ts(server_now)));
                reply(&st, serde_json::json!({"ok": true}))
            }
            Request::Enroll { .. } => unreachable!(),
        }
    }
}

// ------------------------------------------------------------------ fake platform

#[derive(Clone, Default)]
struct Plat(Arc<Mutex<(usize, usize)>>); // (captures, notifications)

impl Platform for Plat {
    fn capture_screenshot(&mut self) -> anyhow::Result<CapturedImage> {
        self.0.lock().unwrap().0 += 1;
        Ok(CapturedImage { jpeg: vec![0xFF; 150_000], width: 1600, height: 900 })
    }
    fn notify(&mut self, _title: &str, _body: &str) {
        self.0.lock().unwrap().1 += 1;
    }
}

// ------------------------------------------------------------------ harness

struct H {
    agent: Agent<Fake, Plat>,
    fake: Fake,
    plat: Plat,
    now: DateTime<Utc>,
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 10, 8, 30, 0).unwrap()
}

fn chrome(url: &str) -> Sample {
    Sample {
        foreground: Some(Foreground { app_name: "Google Chrome".into(), app_identifier: "chrome.exe".into(), domain: parse_address(url), domain_uncertain: false }),
        idle_seconds: 0,
        locked: false,
    }
}

fn app(name: &str, exe: &str) -> Sample {
    Sample { foreground: Some(Foreground { app_name: name.into(), app_identifier: exe.into(), domain: None, domain_uncertain: false }), idle_seconds: 0, locked: false }
}

impl H {
    async fn new() -> H {
        let fake = Fake::new(t0());
        let plat = Plat::default();
        let store = Store::open_in_memory(Cipher::new(&Cipher::random_key())).unwrap();
        let info = DeviceInfo { platform: "windows".into(), device_name: "TEST-PC".into(), os_version: "Windows 11 23H2".into(), agent_version: "1.0.0".into() };
        let agent = Agent::new(fake.clone(), plat.clone(), store, info, None);
        let mut h = H { agent, fake, plat, now: t0() };
        h.agent.start(h.now).await;
        h
    }

    async fn enrolled() -> H {
        let mut h = H::new().await;
        h.agent.enroll("wf-7k2m-qp4d", "TEST-PC", h.now).await.unwrap();
        h
    }

    async fn run(&mut self, secs: u64, sample: &Sample) {
        for _ in 0..secs {
            self.now += Duration::seconds(1);
            self.fake.s().local_now = self.now;
            self.agent.tick(self.now, 1, sample.clone()).await;
        }
    }

    async fn clock_on(&mut self) {
        assert_eq!(self.agent.clock_on(self.now, None).await.unwrap(), ClockOnResult::Started);
    }

    fn events(&self) -> Vec<Event> {
        let (id, _) = self.fake.session();
        self.fake.s().sessions[&id].events.values().cloned().collect()
    }

    fn total(&self, kind: EventKind) -> u64 {
        self.events().iter().filter(|e| e.kind == kind).map(|e| e.duration_seconds).sum()
    }
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn acceptance_1_enrolment_and_used_code() {
    let mut h = H::new().await;
    assert_eq!(h.agent.status().prompt, Some(Prompt::Enroll));
    let token = h.agent.enroll("WF-7K2M-QP4D", "ACERONLINESALES-PC", h.now).await.unwrap();
    assert_eq!(token, "wfd_test");
    assert_eq!(h.agent.status().employee_name.as_deref(), Some("Jane Smith"));

    let mut h2 = H::new().await;
    h2.fake.s().codes.clear(); // already used
    let err = h2.agent.enroll("WF-7K2M-QP4D", "PC", h2.now).await.unwrap_err();
    assert!(err.contains("expire"), "{err}");
    assert!(!h2.agent.is_enrolled());
}

#[tokio::test]
async fn acceptance_9_ten_minutes_gives_five_screenshots_and_matching_activity() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    for _ in 0..5 {
        h.run(60, &chrome("https://app.example.com/orders?id=42&token=abc")).await;
        h.run(60, &app("Notepad", "notepad.exe")).await;
    }
    h.agent.clock_off(h.now, "clock_out").await;

    let (id, _) = h.fake.session();
    let st = h.fake.s();
    let s = &st.sessions[&id];
    assert_eq!(s.screenshots.len(), 5, "one capture every 120 s");
    assert!(!s.open);
    assert_eq!(s.end_reason.as_deref(), Some("clock_out"));
    assert_eq!(s.active, 600, "heartbeat deltas add up to the time clocked on");
    let web: u64 = s.events.values().filter(|e| e.kind == EventKind::Website).map(|e| e.duration_seconds).sum();
    let apps: u64 = s.events.values().filter(|e| e.kind == EventKind::Application).map(|e| e.duration_seconds).sum();
    assert_eq!((web, apps), (300, 300));
    // Acceptance 4: only the registrable domain is ever sent.
    let domains: Vec<_> = s.events.values().filter(|e| !e.domain.is_empty()).map(|e| e.domain.clone()).collect();
    assert!(domains.iter().all(|d| d == "example.com"), "{domains:?}");
    assert!(s.events.values().any(|e| e.kind == EventKind::Switch));
    drop(st);
    assert_eq!(h.plat.0.lock().unwrap().1, 0, "no pop-up per screenshot (the tray icon and clock-on notice cover it)");
}

#[tokio::test]
async fn acceptance_5_excluded_app_and_domain_produce_nothing() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(300, &app("1Password", "1Password.exe")).await;
    h.run(300, &chrome("https://my.netbank.com.au/accounts")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let (id, _) = h.fake.session();
    let st = h.fake.s();
    assert!(st.sessions[&id].events.is_empty(), "{:?}", st.sessions[&id].events);
    assert!(st.sessions[&id].screenshots.is_empty());
    assert_eq!(h.plat.0.lock().unwrap().0, 0, "the screen was never even captured");
}

#[tokio::test]
async fn acceptance_6_idle_segment_opens_and_closes() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    for i in 0..400u64 {
        let mut s = app("Notepad", "notepad.exe");
        s.idle_seconds = i;
        h.run(1, &s).await;
    }
    h.run(30, &app("Notepad", "notepad.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let idle: Vec<_> = h.events().into_iter().filter(|e| e.kind == EventKind::Idle).collect();
    assert_eq!(idle.len(), 1);
    assert_eq!(idle[0].duration_seconds, 100); // idle seconds 300..=399
    let (id, _) = h.fake.session();
    assert_eq!(h.fake.s().sessions[&id].idle, 100);
}

#[tokio::test]
async fn acceptance_7_thirty_minutes_offline_arrives_exactly_once_with_correct_times() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(120, &app("Excel", "excel.exe")).await;
    h.fake.s().online = false;
    h.run(1800, &chrome("https://docs.google.com/x")).await;
    assert!(matches!(h.agent.status().tray, TrayState::Offline(n) if n > 0));
    h.fake.s().online = true;
    h.run(1000, &app("Excel", "excel.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;

    let (id, _) = h.fake.session();
    let st = h.fake.s();
    let s = &st.sessions[&id];
    let total: u64 = s.events.values().filter(|e| e.kind != EventKind::Switch).map(|e| e.duration_seconds).sum();
    assert_eq!(total, 120 + 1800 + 1000, "every second accounted for, none twice");
    assert_eq!(s.active, 2920, "offline heartbeat time was delivered after reconnecting");
    // 2920 s / 120 s = 24 captures; the 20-screenshot local cap only applies to unsent ones.
    let ids: std::collections::HashSet<_> = s.screenshots.iter().map(|x| &x.1).collect();
    assert_eq!(ids.len(), s.screenshots.len(), "no screenshot uploaded twice");
    assert_eq!(s.screenshots.len(), 24);
    // The offline web segment is stamped with when it happened, not when it was uploaded.
    let web = s.events.values().filter(|e| e.kind == EventKind::Website).min_by_key(|e| e.occurred_at.clone()).unwrap();
    assert_eq!(web.occurred_at, agent_core::api::ts(t0() + Duration::seconds(120)));
    assert!(s.ended_at.is_some());
}

#[tokio::test]
async fn acceptance_8_fast_local_clock_is_corrected() {
    let mut h = H::new().await;
    h.fake.s().skew = Duration::minutes(-10); // local clock 10 minutes fast
    h.agent.enroll("WF-7K2M-QP4D", "PC", h.now).await.unwrap();
    h.clock_on().await;
    h.run(200, &app("Notepad", "notepad.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let first = h.events().into_iter().min_by_key(|e| e.occurred_at.clone()).unwrap();
    assert_eq!(first.occurred_at, agent_core::api::ts(t0() - Duration::minutes(10)));
    let (id, _) = h.fake.session();
    let shot = h.fake.s().sessions[&id].screenshots[0].0.clone();
    assert_eq!(shot, agent_core::api::ts(t0() + Duration::seconds(120) - Duration::minutes(10)));
}

#[tokio::test]
async fn acceptance_10_clock_off_stops_everything_immediately() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(130, &app("Notepad", "notepad.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let before_events = h.events().len();
    let before_calls = h.fake.s().calls.len();
    let captures = h.plat.0.lock().unwrap().0;
    h.run(600, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.events().len(), before_events);
    assert_eq!(h.plat.0.lock().unwrap().0, captures);
    let calls: Vec<String> = h.fake.s().calls[before_calls..].to_vec();
    assert!(calls.iter().all(|c| c == "policy"), "only policy refreshes after clock-off: {calls:?}");
    assert_eq!(h.agent.status().tray, TrayState::ClockedOff);
}

#[tokio::test]
async fn revoked_device_stops_without_retry_loop() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(40, &app("Notepad", "notepad.exe")).await;
    h.fake.s().revoked = true;
    h.run(40, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.agent.status().tray, TrayState::Revoked);
    assert_eq!(h.agent.status().prompt, Some(Prompt::Enroll));
    let n = h.fake.s().calls.len();
    h.run(3600, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.fake.s().calls.len(), n, "no calls at all after a 401");
}

#[tokio::test]
async fn bad_batch_is_dropped_and_does_not_block_the_queue() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.fake.s().reject_events_with_400 = true;
    h.run(65, &app("Notepad", "notepad.exe")).await;
    h.fake.s().reject_events_with_400 = false;
    h.run(65, &app("Word", "winword.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let evs = h.events();
    assert!(evs.iter().any(|e| e.app_identifier == "winword.exe"));
    assert_eq!(h.agent.status().queued, 0);
}

#[tokio::test]
async fn policy_must_be_accepted_before_anything_is_collected() {
    let mut h = H::enrolled().await;
    h.fake.s().policy["require_policy_acknowledgement"] = serde_json::json!(true);
    assert_eq!(h.agent.clock_on(h.now, None).await.unwrap(), ClockOnResult::NeedsAcknowledgement);
    assert_eq!(h.agent.status().prompt, Some(Prompt::Policy));
    h.run(30, &app("Notepad", "notepad.exe")).await;
    assert!(h.fake.s().sessions.is_empty(), "no session before acceptance");
    h.agent.accept_policy(h.now).await.unwrap();
    assert_eq!(h.fake.s().acks, vec!["1".to_string()]);
    assert!(h.agent.is_clocked_on());
    // A new policy version mid-session pauses collection until it is accepted again.
    h.fake.s().policy["policy_version"] = serde_json::json!("2");
    h.agent.refresh_policy(h.now).await.unwrap();
    assert_eq!(h.agent.status().tray, TrayState::AwaitingPolicy);
    h.run(200, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.plat.0.lock().unwrap().0, 0);
}

#[tokio::test]
async fn clock_on_while_offline_is_delivered_late_with_its_real_start_time() {
    let mut h = H::enrolled().await;
    h.fake.s().online = false;
    h.clock_on().await;
    h.run(300, &app("Notepad", "notepad.exe")).await;
    h.fake.s().online = true;
    h.run(400, &app("Notepad", "notepad.exe")).await;
    let (id, _) = h.fake.session();
    assert_eq!(h.fake.s().sessions[&id].started_at.as_deref(), Some(agent_core::api::ts(t0()).as_str()));
    h.agent.clock_off(h.now, "clock_out").await;
    assert_eq!(h.total(EventKind::Application), 700);
}

#[tokio::test]
async fn break_pauses_collection_and_counts_break_time() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    h.agent.start_break(h.now).await;
    assert_eq!(h.agent.status().tray, TrayState::PausedBreak);
    h.run(300, &app("Notepad", "notepad.exe")).await;
    h.agent.end_break(h.now).await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    h.agent.clock_off(h.now, "clock_out").await;
    let (id, _) = h.fake.session();
    let st = h.fake.s();
    assert_eq!(st.sessions[&id].brk, 300);
    assert_eq!(st.sessions[&id].active, 120);
    let total: u64 = st.sessions[&id].events.values().map(|e| e.duration_seconds).sum();
    assert_eq!(total, 120);
}

#[tokio::test]
async fn sleep_clocks_off_and_unlock_clocks_back_on() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    h.agent.on_suspend(h.now).await;
    assert!(!h.agent.is_clocked_on());
    let mut locked = app("Notepad", "notepad.exe");
    locked.locked = true;
    h.run(5, &locked).await; // still running a moment before the machine actually sleeps
    assert!(!h.agent.is_clocked_on());
    h.agent.on_resume();
    h.run(5, &locked).await; // lock screen after wake
    assert!(!h.agent.is_clocked_on());
    h.run(1, &app("Notepad", "notepad.exe")).await; // unlocked
    assert!(h.agent.is_clocked_on());
    let st = h.fake.s();
    assert_eq!(st.sessions["S1"].end_reason.as_deref(), Some("sleep"));
    assert!(st.sessions["S2"].open);
}

#[tokio::test]
async fn shutdown_clocks_off_and_does_not_auto_clock_on() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    h.agent.on_os_session_end(h.now).await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    assert!(!h.agent.is_clocked_on());
    assert_eq!(h.fake.s().sessions["S1"].end_reason.as_deref(), Some("shutdown"));
}

#[tokio::test]
async fn admin_pause_ends_session_and_resumes_when_reenabled() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    h.run(60, &app("Notepad", "notepad.exe")).await;
    h.fake.s().policy["monitoring_enabled"] = serde_json::json!(false);
    h.agent.refresh_policy(h.now).await.unwrap();
    h.run(5, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.agent.status().tray, TrayState::PausedByAdmin);
    assert_eq!(h.fake.s().sessions["S1"].end_reason.as_deref(), Some("policy_paused"));
    assert!(h.agent.clock_on(h.now, None).await.is_err());
    h.fake.s().policy["monitoring_enabled"] = serde_json::json!(true);
    h.agent.refresh_policy(h.now).await.unwrap();
    h.run(2, &app("Notepad", "notepad.exe")).await;
    assert!(h.agent.is_clocked_on());
}

#[tokio::test]
async fn outside_working_hours_pauses_collection() {
    let mut h = H::enrolled().await;
    // 08:30 UTC = 19:30 Sydney (AEDT): outside a 09:00 to 17:00 weekday window.
    h.fake.s().policy["working_hours"] = serde_json::json!([{"days": ["mon","tue","wed","thu","fri","sat","sun"], "start": "09:00", "end": "17:00"}]);
    h.agent.refresh_policy(h.now).await.unwrap();
    h.clock_on().await;
    h.run(300, &app("Notepad", "notepad.exe")).await;
    assert_eq!(h.agent.status().tray, TrayState::PausedOutsideHours);
    h.agent.clock_off(h.now, "clock_out").await;
    assert!(h.events().is_empty());
    assert_eq!(h.plat.0.lock().unwrap().0, 0);
}

/// Compile-time check: the app runs the agent on a multi-threaded runtime, so its futures must be Send.
#[allow(dead_code)]
fn agent_futures_are_send<T: Transport + 'static, P: Platform + 'static>(a: &mut Agent<T, P>) {
    fn is_send<F: Send>(_: F) {}
    let now = Utc::now();
    is_send(a.tick(now, 1, Sample::default()));
    is_send(a.clock_on(now, None));
    is_send(a.clock_off(now, "clock_out"));
    is_send(a.enroll("WF-X", "PC", now));
    is_send(a.accept_policy(now));
    is_send(a.on_suspend(now));
    is_send(a.on_os_session_end(now));
    is_send(a.start(now));
}

#[allow(dead_code)]
fn real_transport_agent_is_send(a: &mut Agent<agent_core::transport::HttpTransport, Plat>) {
    agent_futures_are_send(a);
}

#[tokio::test]
async fn no_screenshot_while_the_browser_site_cannot_be_confirmed() {
    let mut h = H::enrolled().await;
    h.clock_on().await;
    let typing = Sample {
        foreground: Some(Foreground { app_name: "Google Chrome".into(), app_identifier: "chrome.exe".into(), domain: None, domain_uncertain: true }),
        idle_seconds: 0,
        locked: false,
    };
    h.run(300, &typing).await;
    h.agent.clock_off(h.now, "clock_out").await;
    assert_eq!(h.plat.0.lock().unwrap().0, 0, "never captured while the site is unknown");
    let evs = h.events();
    assert!(evs.iter().all(|e| e.domain.is_empty() && e.app_name == "Google Chrome"));
    assert_eq!(h.total(EventKind::Application), 300, "time is still counted, as the browser only");
}
