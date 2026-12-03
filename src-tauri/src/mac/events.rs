//! Sleep, wake, shut down / log out and fast user switching, from NSWorkspace notifications.
//! Screen lock itself is detected by the sampler every second.

use block2::RcBlock;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillPowerOffNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSNotificationName};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsEvent {
    Suspend,
    Resume,
    Lock,
    Unlock,
    SessionEnd,
}

pub type Forward = Box<dyn Fn(OsEvent, Option<SyncSender<()>>) + Send + Sync>;

static FORWARD: OnceLock<Forward> = OnceLock::new();
pub static LOCKED: AtomicBool = AtomicBool::new(false);
/// Set at shut down / log out so the menu-bar app lets macOS quit it.
pub static ALLOW_EXIT: AtomicBool = AtomicBool::new(false);

fn deliver(ev: OsEvent) {
    match ev {
        OsEvent::Lock => LOCKED.store(true, Ordering::SeqCst),
        OsEvent::Unlock => LOCKED.store(false, Ordering::SeqCst),
        OsEvent::SessionEnd => ALLOW_EXIT.store(true, Ordering::SeqCst),
        _ => {}
    }
    let Some(f) = FORWARD.get() else { return };
    if matches!(ev, OsEvent::Suspend | OsEvent::SessionEnd) {
        // Wait (bounded) so the clock-off reaches Nifty Hub before the Mac sleeps or shuts down.
        let (tx, rx) = sync_channel(1);
        f(ev, Some(tx));
        let _ = rx.recv_timeout(Duration::from_secs(4));
    } else {
        f(ev, None);
    }
}

/// Call once, on the main thread.
pub fn spawn(forward: Forward) {
    if FORWARD.set(forward).is_err() {
        return;
    }
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let watch = |name: &NSNotificationName, ev: OsEvent| {
        let block: RcBlock<dyn Fn(NonNull<NSNotification>)> = RcBlock::new(move |_n: NonNull<NSNotification>| deliver(ev));
        let token = unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
        // Observers live for the whole life of the app.
        std::mem::forget(token);
    };
    unsafe {
        watch(NSWorkspaceWillSleepNotification, OsEvent::Suspend);
        watch(NSWorkspaceDidWakeNotification, OsEvent::Resume);
        watch(NSWorkspaceWillPowerOffNotification, OsEvent::SessionEnd);
        watch(NSWorkspaceSessionDidResignActiveNotification, OsEvent::Lock);
        watch(NSWorkspaceSessionDidBecomeActiveNotification, OsEvent::Unlock);
    }
}
