//! Small local log file for support. Only this program's own modules log here, and they never
//! log tokens, window titles, URLs, domains, typed text or screenshot content.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 2 * 1024 * 1024;

struct FileLogger {
    path: PathBuf,
    file: Mutex<Option<File>>,
}

impl Log for FileLogger {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= Level::Info && (m.target().starts_with("agent_core") || m.target().starts_with("nifty_hub_workforce"))
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() > MAX_BYTES {
                *guard = None;
                let _ = std::fs::rename(&self.path, self.path.with_extension("old.log"));
            }
        }
        if guard.is_none() {
            *guard = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(f) = guard.as_mut() {
            let _ = writeln!(f, "{} {:<5} {}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"), r.level(), r.args());
        }
    }

    fn flush(&self) {
        if let Ok(mut g) = self.file.lock() {
            if let Some(f) = g.as_mut() {
                let _ = f.flush();
            }
        }
    }
}

pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let logger = FileLogger { path: dir.join("agent.log"), file: Mutex::new(None) };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}
