//! A hidden top-level window on its own thread that receives sleep/resume, lock/unlock and
//! shutdown/sign-out notifications, and forwards them to the engine.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, TranslateMessage, MSG, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, WINDOW_EX_STYLE, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_WTSSESSION_CHANGE,
    WNDCLASSW, WS_OVERLAPPED, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_UNLOCK,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsEvent {
    Suspend,
    Resume,
    Lock,
    Unlock,
    SessionEnd,
}

/// The engine calls `done.send(())` once it has handled a blocking event.
pub type Forward = Box<dyn Fn(OsEvent, Option<SyncSender<()>>) + Send + Sync>;

static FORWARD: OnceLock<Forward> = OnceLock::new();
pub static LOCKED: AtomicBool = AtomicBool::new(false);
/// Set when the OS is shutting down, so the tray app may exit (used on macOS; never set here).
pub static ALLOW_EXIT: AtomicBool = AtomicBool::new(false);

fn send(ev: OsEvent) {
    if let Some(f) = FORWARD.get() {
        f(ev, None);
    }
}

/// Forwards and waits (bounded) so we can clock off before Windows sleeps or shuts down.
fn send_and_wait(ev: OsEvent, timeout: Duration) {
    if let Some(f) = FORWARD.get() {
        let (tx, rx) = sync_channel(1);
        f(ev, Some(tx));
        let _ = rx.recv_timeout(timeout);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_POWERBROADCAST => {
            match wparam.0 as u32 {
                PBT_APMSUSPEND => send_and_wait(OsEvent::Suspend, Duration::from_secs(4)),
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => send(OsEvent::Resume),
                _ => {}
            }
            return LRESULT(1);
        }
        WM_WTSSESSION_CHANGE => match wparam.0 as u32 {
            WTS_SESSION_LOCK => {
                LOCKED.store(true, Ordering::SeqCst);
                send(OsEvent::Lock);
            }
            WTS_SESSION_UNLOCK => {
                LOCKED.store(false, Ordering::SeqCst);
                send(OsEvent::Unlock);
            }
            WTS_SESSION_LOGOFF => send_and_wait(OsEvent::SessionEnd, Duration::from_secs(4)),
            _ => {}
        },
        WM_QUERYENDSESSION => {
            let _ = ShutdownBlockReasonCreate(hwnd, w!("Clocking you off in Nifty Hub..."));
            send_and_wait(OsEvent::SessionEnd, Duration::from_secs(4));
            let _ = ShutdownBlockReasonDestroy(hwnd);
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // Normally already handled at WM_QUERYENDSESSION; this is a no-op then.
                send_and_wait(OsEvent::SessionEnd, Duration::from_secs(3));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn spawn(forward: Forward) {
    if FORWARD.set(forward).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("os-events".into())
        .spawn(|| unsafe {
            let Ok(hinstance) = GetModuleHandleW(None) else {
                log::error!("GetModuleHandle failed; sleep and shutdown will not be detected");
                return;
            };
            let class = w!("NiftyHubWorkforceEvents");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinstance.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            // A hidden top-level window (not message-only): only top-level windows receive
            // WM_QUERYENDSESSION and WM_POWERBROADCAST.
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("Nifty Hub Workforce"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    log::error!("could not create the event window: {e}");
                    return;
                }
            };
            if let Err(e) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
                log::warn!("lock/unlock notifications unavailable: {e}");
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .expect("spawn os-events thread");
}
