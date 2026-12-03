//! Tray app: wires the platform-independent agent to Windows, the tray menu and the small
//! enrolment / policy / quit windows.

use crate::os::events::{self, OsEvent, ALLOW_EXIT, LOCKED};
use crate::os::{capture, sampler::Sampler, secrets, system};
use agent_core::crypto::Cipher;
use agent_core::store::Store;
use agent_core::transport::HttpTransport;
use agent_core::{Agent, CapturedImage, ClockOnResult, DeviceInfo, Platform, Prompt, Sample, Status, TrayState};
use chrono::Utc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{mpsc, oneshot, watch};

const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const HUB_URL: &str = "https://niftyhub.ai";
const TRAY_ID: &str = "main";

/// The sampler only looks at the foreground window while this is true (clocked on, not on break).
static COLLECTING: AtomicBool = AtomicBool::new(false);

const ICON_GREEN: &[u8] = include_bytes!("../icons/tray-green.png");
const ICON_AMBER: &[u8] = include_bytes!("../icons/tray-amber.png");
const ICON_GREY: &[u8] = include_bytes!("../icons/tray-grey.png");
const ICON_RED: &[u8] = include_bytes!("../icons/tray-red.png");

enum Cmd {
    Enroll { code: String, device_name: String, reply: oneshot::Sender<Result<String, String>> },
    ClockOn { reply: Option<oneshot::Sender<Result<ClockOnResult, String>>> },
    ClockOff,
    StartBreak,
    EndBreak,
    AcceptPolicy { reply: oneshot::Sender<Result<(), String>> },
    DeclinePolicy,
    PolicyText { reply: oneshot::Sender<Option<(String, String)>> },
    Os(OsEvent, Option<SyncSender<()>>),
    ClockOffAndQuit,
    Uninstall,
}

struct TrayItems {
    status: MenuItem<Wry>,
    clock_on: MenuItem<Wry>,
    clock_off: MenuItem<Wry>,
    start_break: MenuItem<Wry>,
    end_break: MenuItem<Wry>,
}

struct Shared {
    tx: mpsc::UnboundedSender<Cmd>,
    status: Mutex<Option<Status>>,
    items: TrayItems,
}

struct WinPlatform {
    app: AppHandle,
}

impl Platform for WinPlatform {
    fn capture_screenshot(&mut self) -> anyhow::Result<CapturedImage> {
        capture::capture_all_screens()
    }
    fn notify(&mut self, title: &str, body: &str) {
        notify(&self.app, title, body);
    }
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        log::warn!("notification failed: {e}");
    }
}

// ------------------------------------------------------------------------- entry point

pub fn run() {
    let uninstall = std::env::args().any(|a| a == "--uninstall-cleanup");
    if !uninstall {
        crate::logger::init(&system::data_dir().join("logs"));
        log::info!("Nifty Hub Workforce {AGENT_VERSION} starting");
    }

    tauri::Builder::default()
        // Must be the first plugin. A second launch forwards its arguments here and exits.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if argv.iter().any(|a| a == "--uninstall-cleanup") {
                if let Some(s) = app.try_state::<Shared>() {
                    let _ = s.tx.send(Cmd::Uninstall);
                }
            } else if app.try_state::<Shared>().and_then(|s| s.status.lock().ok().and_then(|g| g.clone())).map(|s| s.enrolled).unwrap_or(false) {
                notify(app, "Nifty Hub Workforce is already running", "Use the tray icon near the clock to clock on or off.");
            } else {
                open_window(app, Prompt::Enroll);
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_setup_info,
            enroll,
            clock_on_now,
            get_policy,
            accept_policy,
            decline_policy,
            quit_choice,
            uninstall_app,
            close_window
        ])
        .setup(move |app| {
            if uninstall {
                // No other copy was running: clean up directly and leave.
                cleanup_local_data();
                std::process::exit(0);
            }
            setup(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to start Nifty Hub Workforce")
        .run(|_app, event| {
            // Closing the last small window must not quit the tray app.
            if let RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() && !ALLOW_EXIT.load(Ordering::SeqCst) {
                    api.prevent_exit();
                }
            }
        });
}

/// Removes everything this app stores: token, encrypted queue, key, logs, launch-at-sign-in.
fn cleanup_local_data() {
    secrets::delete_token();
    secrets::delete_queue_key();
    system::disable_autostart();
    let dir = system::data_dir();
    for _ in 0..10 {
        if !dir.exists() || std::fs::remove_dir_all(&dir).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    system::remove_app_files();
}

fn open_store() -> anyhow::Result<Store> {
    let dir = system::data_dir();
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("queue.db");
    let (key, fresh) = secrets::load_or_create_key(&dir.join("queue.key"))?;
    if fresh {
        for f in ["queue.db", "queue.db-wal", "queue.db-shm"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
    }
    match Store::open(&db, Cipher::new(&key)) {
        Ok(s) => Ok(s),
        Err(e) => {
            log::error!("offline queue unreadable ({e}); starting a new one");
            for f in ["queue.db", "queue.db-wal", "queue.db-shm"] {
                let _ = std::fs::remove_file(dir.join(f));
            }
            Store::open(&db, Cipher::new(&key))
        }
    }
}

fn setup(app: &AppHandle) -> anyhow::Result<()> {
    // macOS: a menu-bar app, no Dock icon.
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }

    // Tray
    let items = TrayItems {
        status: MenuItem::with_id(app, "status", "Nifty Hub Workforce", false, None::<&str>)?,
        clock_on: MenuItem::with_id(app, "clock_on", "Clock on", true, None::<&str>)?,
        clock_off: MenuItem::with_id(app, "clock_off", "Clock off", false, None::<&str>)?,
        start_break: MenuItem::with_id(app, "start_break", "Start break", false, None::<&str>)?,
        end_break: MenuItem::with_id(app, "end_break", "End break", false, None::<&str>)?,
    };
    let open_hub = MenuItem::with_id(app, "open_hub", "Open Nifty Hub", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[&items.status, &sep1, &items.clock_on, &items.clock_off, &items.start_break, &items.end_break, &sep2, &open_hub, &quit],
    )?;
    // macOS has no uninstaller, so the app removes itself and all its data from the menu.
    #[cfg(target_os = "macos")]
    {
        let sep3 = PredefinedMenuItem::separator(app)?;
        let uninstall = MenuItem::with_id(app, "uninstall", "Uninstall Nifty Hub Workforce...", true, None::<&str>)?;
        menu.append_items(&[&sep3, &uninstall])?;
    }
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(Image::from_bytes(ICON_GREY)?)
        .tooltip("Nifty Hub Workforce")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, ev| on_menu(app, ev.id().as_ref()))
        .build(app)?;

    // Engine
    let (tx, rx) = mpsc::unbounded_channel();
    app.manage(Shared { tx: tx.clone(), status: Mutex::new(None), items });

    let store = open_store()?;
    let token = secrets::load_token();
    let info = DeviceInfo {
        platform: system::PLATFORM.into(),
        device_name: system::computer_name(),
        os_version: system::os_version(),
        agent_version: AGENT_VERSION.into(),
    };
    let transport = HttpTransport::new(agent_core::api::DEFAULT_ENDPOINT, AGENT_VERSION)?;
    let agent = Agent::new(transport, WinPlatform { app: app.clone() }, store, info, token.clone());
    if token.is_some() {
        system::enable_autostart();
    }

    // Sampler thread (COM / UI Automation live on this thread only).
    let (sample_tx, sample_rx) = watch::channel(Sample::default());
    std::thread::Builder::new().name("sampler".into()).spawn(move || {
        let mut sampler = Sampler::new();
        loop {
            let locked = LOCKED.load(Ordering::SeqCst);
            let s = if COLLECTING.load(Ordering::SeqCst) {
                sampler.sample(locked)
            } else {
                // Clocked off or on a break: don't look at the foreground window at all.
                Sample {
                    foreground: None,
                    idle_seconds: crate::os::sampler::idle_seconds(),
                    locked: locked || crate::os::sampler::is_locked(),
                }
            };
            sample_tx.send_replace(s);
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;

    // OS notifications (sleep, lock, shutdown).
    let os_tx = tx.clone();
    events::spawn(Box::new(move |ev, done| {
        let _ = os_tx.send(Cmd::Os(ev, done));
    }));

    let handle = app.clone();
    tauri::async_runtime::spawn(engine(agent, rx, handle, sample_rx));
    Ok(())
}

// ------------------------------------------------------------------------- engine task

async fn engine(mut agent: Agent<HttpTransport, WinPlatform>, mut rx: mpsc::UnboundedReceiver<Cmd>, app: AppHandle, sample_rx: watch::Receiver<Sample>) {
    agent.start(Utc::now()).await;
    let mut prev: Option<Status> = None;
    publish(&app, &agent.status(), &mut prev);

    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last = Instant::now();
    let mut uninstalling = false;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let elapsed = last.elapsed();
                let dt = (elapsed.as_millis() as u64 + 500) / 1000;
                if dt == 0 {
                    continue;
                }
                last += Duration::from_secs(dt);
                if elapsed > Duration::from_secs(30) {
                    last = Instant::now();
                }
                let sample = sample_rx.borrow().clone();
                agent.tick(Utc::now(), dt, sample).await;
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                let now = Utc::now();
                match cmd {
                    Cmd::Enroll { code, device_name, reply } => {
                        let r = match agent.enroll(&code, &device_name, now).await {
                            Ok(token) => match secrets::save_token(&token) {
                                Ok(()) => {
                                    system::enable_autostart();
                                    Ok(agent.status().employee_name.unwrap_or_default())
                                }
                                Err(e) => {
                                    log::error!("{e}");
                                    Err("Enrolled, but Windows wouldn't store the sign-in securely. Please try again.".into())
                                }
                            },
                            Err(e) => Err(e),
                        };
                        let _ = reply.send(r);
                    }
                    Cmd::ClockOn { reply } => {
                        let r = agent.clock_on(now, None).await;
                        match (&r, reply.is_some()) {
                            (Ok(ClockOnResult::Started), _) => {
                                notify(&app, "Clocked on", "Your activity and frequent screenshots of your screens are being recorded until you clock off.");
                                check_capture_permission(&app);
                            }
                            (Ok(ClockOnResult::NeedsAcknowledgement), _) => open_window(&app, Prompt::Policy),
                            (Err(m), false) => notify(&app, "Couldn't clock on", m),
                            _ => {}
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(r);
                        }
                    }
                    Cmd::ClockOff => {
                        agent.clock_off(now, "clock_out").await;
                        notify(&app, "Clocked off", "Nothing is recorded while you're clocked off.");
                    }
                    Cmd::StartBreak => agent.start_break(now).await,
                    Cmd::EndBreak => agent.end_break(now).await,
                    Cmd::AcceptPolicy { reply } => {
                        let r = agent.accept_policy(now).await;
                        let started = r.is_ok() && agent.is_clocked_on();
                        let _ = reply.send(r);
                        if started {
                            notify(&app, "Clocked on", "Your activity and frequent screenshots of your screens are being recorded until you clock off.");
                            check_capture_permission(&app);
                        }
                    }
                    Cmd::DeclinePolicy => agent.decline_policy(),
                    Cmd::PolicyText { reply } => {
                        let _ = reply.send(agent.policy_text());
                    }
                    Cmd::Os(ev, done) => {
                        match ev {
                            OsEvent::Suspend => {
                                let _ = tokio::time::timeout(Duration::from_millis(3500), agent.on_suspend(now)).await;
                            }
                            OsEvent::SessionEnd => {
                                let _ = tokio::time::timeout(Duration::from_millis(3500), agent.on_os_session_end(now)).await;
                            }
                            OsEvent::Resume => agent.on_resume(),
                            OsEvent::Lock | OsEvent::Unlock => {}
                        }
                        if let Some(d) = done {
                            let _ = d.send(());
                        }
                    }
                    Cmd::ClockOffAndQuit => {
                        let _ = tokio::time::timeout(Duration::from_secs(8), agent.clock_off(now, "clock_out")).await;
                        app.exit(0);
                        return;
                    }
                    Cmd::Uninstall => {
                        log::info!("uninstall requested: clocking off and removing local data");
                        let _ = tokio::time::timeout(Duration::from_secs(5), agent.clock_off(now, "clock_out")).await;
                        uninstalling = true;
                        break;
                    }
                }
            }
        }
        if let Some(w) = agent.take_warning() {
            notify(&app, "Nifty Hub Workforce", &w);
        }
        publish(&app, &agent.status(), &mut prev);
    }

    drop(agent); // closes the encrypted queue so its files can be deleted
    if uninstalling {
        cleanup_local_data();
        app.exit(0);
    }
}

/// macOS asks once for Screen Recording. Until it is allowed, screenshots are skipped.
fn check_capture_permission(app: &AppHandle) {
    if !capture::has_permission() {
        capture::request_permission();
        notify(
            app,
            "Screen Recording permission needed",
            "Open System Settings > Privacy & Security > Screen Recording and turn on Nifty Hub Workforce.",
        );
    }
}

// ------------------------------------------------------------------------- tray state

fn publish(app: &AppHandle, st: &Status, prev: &mut Option<Status>) {
    COLLECTING.store(st.clocked_on && !st.on_break, Ordering::SeqCst);
    if prev.as_ref() == Some(st) {
        return;
    }
    let shared = app.state::<Shared>();
    if let Ok(mut g) = shared.status.lock() {
        *g = Some(st.clone());
    }

    let label = st.tray.label();
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(format!("Nifty Hub Workforce: {label}")));
        let icon = match st.tray {
            TrayState::Monitoring => ICON_GREEN,
            TrayState::Idle | TrayState::PausedBreak | TrayState::PausedOutsideHours | TrayState::PausedByAdmin | TrayState::AwaitingPolicy => {
                ICON_AMBER
            }
            TrayState::Offline(_) | TrayState::Error(_) | TrayState::Revoked => ICON_RED,
            TrayState::ClockedOff | TrayState::NotEnrolled => ICON_GREY,
        };
        if let Ok(img) = Image::from_bytes(icon) {
            let _ = tray.set_icon(Some(img));
        }
    }

    let i = &shared.items;
    let who = st.employee_name.as_deref().filter(|n| !n.is_empty()).map(|n| format!("{n}: ")).unwrap_or_default();
    let _ = i.status.set_text(format!("{who}{label}"));
    // Clickable only when something needs the employee (enrolment or the policy).
    let _ = i.status.set_enabled(st.prompt.is_some());
    let _ = i.clock_on.set_text(if st.enrolled { "Clock on" } else { "Set up this computer..." });
    let _ = i.clock_on.set_enabled(!st.clocked_on);
    let _ = i.clock_off.set_enabled(st.clocked_on);
    let _ = i.start_break.set_enabled(st.clocked_on && !st.on_break);
    let _ = i.end_break.set_enabled(st.clocked_on && st.on_break);

    if st.tray == TrayState::Revoked && prev.as_ref().map(|p| p.tray != TrayState::Revoked).unwrap_or(true) {
        secrets::delete_token();
    }
    if st.prompt != prev.as_ref().and_then(|p| p.prompt) {
        if let Some(p) = st.prompt {
            open_window(app, p);
        }
    }
    *prev = Some(st.clone());
}

fn current_status(app: &AppHandle) -> Option<Status> {
    app.try_state::<Shared>().and_then(|s| s.status.lock().ok().and_then(|g| g.clone()))
}

fn send(app: &AppHandle, cmd: Cmd) {
    if let Some(s) = app.try_state::<Shared>() {
        let _ = s.tx.send(cmd);
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    let enrolled = current_status(app).map(|s| s.enrolled).unwrap_or(false);
    match id {
        "status" => {
            if let Some(p) = current_status(app).and_then(|s| s.prompt) {
                open_window(app, p);
            }
        }
        "clock_on" if !enrolled => open_window(app, Prompt::Enroll),
        "clock_on" => send(app, Cmd::ClockOn { reply: None }),
        "clock_off" => send(app, Cmd::ClockOff),
        "start_break" => send(app, Cmd::StartBreak),
        "end_break" => send(app, Cmd::EndBreak),
        "uninstall" => open_named(app, "uninstall", "uninstall.html", "Uninstall Nifty Hub Workforce", 440.0, 260.0),
        "open_hub" => {
            let _ = app.opener().open_url(HUB_URL, None::<&str>);
        }
        "quit" => {
            if current_status(app).map(|s| s.clocked_on).unwrap_or(false) {
                open_named(app, "quit", "quit.html", "Quit Nifty Hub Workforce", 440.0, 250.0);
            } else {
                app.exit(0);
            }
        }
        _ => {}
    }
}

fn open_window(app: &AppHandle, p: Prompt) {
    match p {
        Prompt::Enroll => open_named(app, "enroll", "enroll.html", "Set up Nifty Hub Workforce", 480.0, 600.0),
        Prompt::Policy => open_named(app, "policy", "policy.html", "Monitoring policy", 560.0, 640.0),
    }
}

fn open_named(app: &AppHandle, label: &str, file: &str, title: &str, w: f64, h: f64) {
    let app = app.clone();
    let (label, file, title) = (label.to_string(), file.to_string(), title.to_string());
    // Built off the main thread: creating a window synchronously there can deadlock on Windows.
    tauri::async_runtime::spawn(async move {
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            return;
        }
        if let Err(e) = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App(file.into()))
            .title(title)
            .inner_size(w, h)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .center()
            .focused(true)
            .always_on_top(true)
            .build()
        {
            log::error!("could not open the {label} window: {e}");
        }
    });
}

// ------------------------------------------------------------------------- window commands

async fn ask<T>(state: &State<'_, Shared>, make: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> Result<T, String> {
    let (tx, rx) = oneshot::channel();
    state.tx.send(make(tx)).map_err(|_| "The agent isn't running.".to_string())?;
    rx.await.map_err(|_| "The agent stopped unexpectedly.".to_string())
}

#[derive(serde::Serialize)]
struct SetupInfo {
    device_name: String,
    employee_name: Option<String>,
    enrolled: bool,
}

#[tauri::command]
async fn get_setup_info(app: AppHandle) -> Result<SetupInfo, String> {
    let st = current_status(&app);
    Ok(SetupInfo {
        device_name: system::computer_name(),
        employee_name: st.as_ref().and_then(|s| s.employee_name.clone()),
        enrolled: st.map(|s| s.enrolled).unwrap_or(false),
    })
}

#[tauri::command]
async fn enroll(state: State<'_, Shared>, code: String, device_name: String) -> Result<String, String> {
    ask(&state, |reply| Cmd::Enroll { code, device_name, reply }).await?
}

#[tauri::command]
async fn clock_on_now(state: State<'_, Shared>) -> Result<String, String> {
    match ask(&state, |reply| Cmd::ClockOn { reply: Some(reply) }).await?? {
        ClockOnResult::NeedsAcknowledgement => Ok("policy".into()),
        _ => Ok("started".into()),
    }
}

#[derive(serde::Serialize)]
struct PolicyView {
    version: String,
    text: String,
}

#[tauri::command]
async fn get_policy(state: State<'_, Shared>) -> Result<PolicyView, String> {
    let p = ask(&state, |reply| Cmd::PolicyText { reply }).await?;
    p.map(|(version, text)| PolicyView { version, text }).ok_or_else(|| "The policy hasn't loaded yet. Check your connection.".into())
}

#[tauri::command]
async fn accept_policy(state: State<'_, Shared>) -> Result<(), String> {
    ask(&state, |reply| Cmd::AcceptPolicy { reply }).await?
}

#[tauri::command]
async fn decline_policy(state: State<'_, Shared>) -> Result<(), String> {
    state.tx.send(Cmd::DeclinePolicy).map_err(|_| "The agent isn't running.".to_string())
}

#[tauri::command]
async fn quit_choice(app: AppHandle, state: State<'_, Shared>, choice: String) -> Result<(), String> {
    match choice.as_str() {
        "clock_off" => state.tx.send(Cmd::ClockOffAndQuit).map_err(|_| "The agent isn't running.".to_string()),
        "stay" => {
            app.exit(0);
            Ok(())
        }
        _ => Ok(()),
    }
}

#[tauri::command]
async fn uninstall_app(state: State<'_, Shared>) -> Result<(), String> {
    state.tx.send(Cmd::Uninstall).map_err(|_| "The agent isn't running.".to_string())
}

#[tauri::command]
async fn close_window(window: WebviewWindow) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}
