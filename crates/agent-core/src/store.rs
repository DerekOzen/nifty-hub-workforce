//! Offline queue in SQLite. Every event, screenshot and setting is sealed with AES-256-GCM before
//! it is written, so the file on disk holds only ciphertext plus row bookkeeping (sequence
//! numbers, random session ids, timestamps, retry counts).

use crate::crypto::Cipher;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::Path;

pub const MAX_EVENTS: i64 = 50_000;
pub const MAX_EVENT_AGE_DAYS: i64 = 7;
pub const MAX_SCREENSHOTS: i64 = 20;

/// Activity event as stored. `occurred_local` is local wall-clock time; `offset_ms` is the
/// server-minus-local offset known when it was recorded (None if not known yet).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredEvent {
    pub event_id: String,
    pub kind: crate::api::EventKind,
    pub app_name: String,
    pub app_identifier: String,
    pub domain: String,
    pub duration_seconds: u64,
    pub occurred_local: DateTime<Utc>,
    pub offset_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredShot {
    pub screenshot_id: String,
    pub captured_local: DateTime<Utc>,
    pub offset_ms: Option<i64>,
    pub app_name: String,
    pub width: u32,
    pub height: u32,
    pub jpeg_base64: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub local_id: String,
    pub server_id: Option<String>,
    pub work_location: String,
    pub started_local: DateTime<Utc>,
    pub start_offset_ms: Option<i64>,
    pub ended_local: Option<DateTime<Utc>>,
    pub end_offset_ms: Option<i64>,
    pub end_reason: Option<String>,
    pub end_sent: bool,
}

#[derive(Debug, Clone)]
pub struct QueuedEvent {
    pub seq: i64,
    pub attempts: i64,
    pub ev: StoredEvent,
}

#[derive(Debug, Clone)]
pub struct QueuedShot {
    pub seq: i64,
    pub attempts: i64,
    pub shot: StoredShot,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    pub events: usize,
    pub screenshots: usize,
}

pub struct Store {
    conn: Connection,
    cipher: Cipher,
}

fn t(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

impl Store {
    pub fn open(path: &Path, cipher: Cipher) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn, cipher)
    }

    pub fn open_in_memory(cipher: Cipher) -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?, cipher)
    }

    fn init(conn: Connection, cipher: Cipher) -> anyhow::Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA secure_delete=ON;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS sessions (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 local_id TEXT NOT NULL UNIQUE,
                 server_id TEXT,
                 work_location TEXT NOT NULL,
                 started_local TEXT NOT NULL,
                 start_offset_ms INTEGER,
                 ended_local TEXT,
                 end_offset_ms INTEGER,
                 end_reason TEXT,
                 end_sent INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS events (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 local_session TEXT NOT NULL,
                 created_local TEXT NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 payload BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS events_session ON events(local_session, seq);
             CREATE TABLE IF NOT EXISTS screenshots (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 local_session TEXT NOT NULL,
                 created_local TEXT NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 payload BLOB NOT NULL);",
        )?;
        Ok(Self { conn, cipher })
    }

    // ---- settings -------------------------------------------------------------------------

    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> anyhow::Result<Option<T>> {
        let blob: Option<Vec<u8>> =
            self.conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?;
        match blob {
            None => Ok(None),
            Some(b) => Ok(Some(serde_json::from_slice(&self.cipher.open(&b)?)?)),
        }
    }

    pub fn put_json<T: Serialize>(&self, key: &str, value: &T) -> anyhow::Result<()> {
        let sealed = self.cipher.seal(&serde_json::to_vec(value)?);
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, sealed],
        )?;
        Ok(())
    }

    // ---- sessions -------------------------------------------------------------------------

    pub fn insert_session(&self, s: &SessionRow) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO sessions(local_id, server_id, work_location, started_local, start_offset_ms)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![s.local_id, s.server_id, s.work_location, s.started_local.to_rfc3339(), s.start_offset_ms],
        )?;
        Ok(())
    }

    pub fn sessions(&self) -> anyhow::Result<Vec<SessionRow>> {
        let mut st = self.conn.prepare(
            "SELECT local_id, server_id, work_location, started_local, start_offset_ms, ended_local,
                    end_offset_ms, end_reason, end_sent FROM sessions ORDER BY seq",
        )?;
        let rows = st
            .query_map([], |r| {
                let ended: Option<String> = r.get(5)?;
                Ok(SessionRow {
                    local_id: r.get(0)?,
                    server_id: r.get(1)?,
                    work_location: r.get(2)?,
                    started_local: t(&r.get::<_, String>(3)?)?,
                    start_offset_ms: r.get(4)?,
                    ended_local: ended.as_deref().map(t).transpose()?,
                    end_offset_ms: r.get(6)?,
                    end_reason: r.get(7)?,
                    end_sent: r.get::<_, i64>(8)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn session(&self, local_id: &str) -> anyhow::Result<Option<SessionRow>> {
        Ok(self.sessions()?.into_iter().find(|s| s.local_id == local_id))
    }

    pub fn set_server_id(&self, local_id: &str, server_id: &str) -> anyhow::Result<()> {
        self.conn.execute("UPDATE sessions SET server_id=?2 WHERE local_id=?1", params![local_id, server_id])?;
        Ok(())
    }

    pub fn end_session(&self, local_id: &str, ended: DateTime<Utc>, offset_ms: Option<i64>, reason: &str) -> anyhow::Result<()> {
        self.conn.execute(
            "UPDATE sessions SET ended_local=?2, end_offset_ms=?3, end_reason=?4 WHERE local_id=?1 AND ended_local IS NULL",
            params![local_id, ended.to_rfc3339(), offset_ms, reason],
        )?;
        Ok(())
    }

    pub fn mark_end_sent(&self, local_id: &str) -> anyhow::Result<()> {
        self.conn.execute("UPDATE sessions SET end_sent=1 WHERE local_id=?1", [local_id])?;
        Ok(())
    }

    /// Removes a session and everything queued for it (used when the server refuses it outright).
    pub fn drop_session(&self, local_id: &str) -> anyhow::Result<Dropped> {
        let ev = self.conn.execute("DELETE FROM events WHERE local_session=?1", [local_id])?;
        let sh = self.conn.execute("DELETE FROM screenshots WHERE local_session=?1", [local_id])?;
        self.conn.execute("DELETE FROM sessions WHERE local_id=?1", [local_id])?;
        Ok(Dropped { events: ev, screenshots: sh })
    }

    /// Deletes sessions that are fully delivered.
    pub fn prune_sessions(&self) -> anyhow::Result<()> {
        self.conn.execute(
            "DELETE FROM sessions WHERE end_sent=1
               AND NOT EXISTS (SELECT 1 FROM events e WHERE e.local_session=sessions.local_id)
               AND NOT EXISTS (SELECT 1 FROM screenshots s WHERE s.local_session=sessions.local_id)",
            [],
        )?;
        Ok(())
    }

    // ---- events ---------------------------------------------------------------------------

    pub fn push_events(&mut self, local_session: &str, events: &[StoredEvent], now: DateTime<Utc>) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare("INSERT INTO events(local_session, created_local, payload) VALUES(?1, ?2, ?3)")?;
            for e in events {
                st.execute(params![local_session, now.to_rfc3339(), self.cipher.seal(&serde_json::to_vec(e)?)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn events_for(&self, local_session: &str, limit: usize) -> anyhow::Result<Vec<QueuedEvent>> {
        let mut st = self
            .conn
            .prepare("SELECT seq, attempts, payload FROM events WHERE local_session=?1 ORDER BY seq LIMIT ?2")?;
        let rows: Vec<(i64, i64, Vec<u8>)> =
            st.query_map(params![local_session, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (seq, attempts, blob) in rows {
            match self.cipher.open(&blob).and_then(|p| Ok(serde_json::from_slice::<StoredEvent>(&p)?)) {
                Ok(ev) => out.push(QueuedEvent { seq, attempts, ev }),
                Err(_) => {
                    // Unreadable row (e.g. key lost): drop it so it can't block the queue.
                    log::warn!("dropping unreadable queued event row");
                    self.conn.execute("DELETE FROM events WHERE seq=?1", [seq])?;
                }
            }
        }
        Ok(out)
    }

    pub fn delete_events(&mut self, seqs: &[i64]) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        for s in seqs {
            tx.execute("DELETE FROM events WHERE seq=?1", [s])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn bump_event_attempts(&mut self, seqs: &[i64]) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        for s in seqs {
            tx.execute("UPDATE events SET attempts=attempts+1 WHERE seq=?1", [s])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn event_count(&self) -> anyhow::Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?)
    }

    // ---- screenshots ----------------------------------------------------------------------

    pub fn push_screenshot(&self, local_session: &str, shot: &StoredShot, now: DateTime<Utc>) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO screenshots(local_session, created_local, payload) VALUES(?1, ?2, ?3)",
            params![local_session, now.to_rfc3339(), self.cipher.seal(&serde_json::to_vec(shot)?)],
        )?;
        Ok(())
    }

    pub fn screenshots_for(&self, local_session: &str) -> anyhow::Result<Vec<QueuedShot>> {
        let mut st = self.conn.prepare("SELECT seq, attempts, payload FROM screenshots WHERE local_session=?1 ORDER BY seq")?;
        let rows: Vec<(i64, i64, Vec<u8>)> =
            st.query_map([local_session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for (seq, attempts, blob) in rows {
            match self.cipher.open(&blob).and_then(|p| Ok(serde_json::from_slice::<StoredShot>(&p)?)) {
                Ok(shot) => out.push(QueuedShot { seq, attempts, shot }),
                Err(_) => {
                    log::warn!("dropping unreadable queued screenshot row");
                    self.conn.execute("DELETE FROM screenshots WHERE seq=?1", [seq])?;
                }
            }
        }
        Ok(out)
    }

    pub fn delete_screenshot(&self, seq: i64) -> anyhow::Result<()> {
        self.conn.execute("DELETE FROM screenshots WHERE seq=?1", [seq])?;
        Ok(())
    }

    pub fn bump_screenshot_attempts(&self, seq: i64) -> anyhow::Result<()> {
        self.conn.execute("UPDATE screenshots SET attempts=attempts+1 WHERE seq=?1", [seq])?;
        Ok(())
    }

    pub fn screenshot_count(&self) -> anyhow::Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM screenshots", [], |r| r.get(0))?)
    }

    // ---- caps -----------------------------------------------------------------------------

    /// Enforces 50,000 events / 7 days and 20 screenshots, dropping the oldest.
    pub fn enforce_caps(&self, now: DateTime<Utc>) -> anyhow::Result<Dropped> {
        let cutoff = (now - chrono::Duration::days(MAX_EVENT_AGE_DAYS)).to_rfc3339();
        let mut events = self.conn.execute("DELETE FROM events WHERE created_local < ?1", [cutoff])?;
        events += self.conn.execute(
            "DELETE FROM events WHERE seq IN (SELECT seq FROM events ORDER BY seq DESC LIMIT -1 OFFSET ?1)",
            [MAX_EVENTS],
        )?;
        let screenshots = self.conn.execute(
            "DELETE FROM screenshots WHERE seq IN (SELECT seq FROM screenshots ORDER BY seq DESC LIMIT -1 OFFSET ?1)",
            [MAX_SCREENSHOTS],
        )?;
        Ok(Dropped { events, screenshots })
    }

    pub fn queued_total(&self) -> i64 {
        self.event_count().unwrap_or(0) + self.screenshot_count().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::EventKind;

    fn store() -> Store {
        Store::open_in_memory(Cipher::new(&Cipher::random_key())).unwrap()
    }

    fn ev(i: usize) -> StoredEvent {
        StoredEvent {
            event_id: format!("e{i}"),
            kind: EventKind::Application,
            app_name: "Notepad".into(),
            app_identifier: "notepad.exe".into(),
            domain: String::new(),
            duration_seconds: 1,
            occurred_local: Utc::now(),
            offset_ms: None,
        }
    }

    #[test]
    fn nothing_readable_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        {
            let mut s = Store::open(&path, Cipher::new(&Cipher::random_key())).unwrap();
            s.put_json("settings", &serde_json::json!({"employee_name": "Jane Smith"})).unwrap();
            let mut e = ev(1);
            e.domain = "supersecretdomain.com".into();
            s.push_events("sess", &[e], Utc::now()).unwrap();
        }
        let mut raw = std::fs::read(&path).unwrap();
        for f in ["q.db-wal", "q.db-shm"] {
            if let Ok(b) = std::fs::read(dir.path().join(f)) {
                raw.extend(b);
            }
        }
        let hay = String::from_utf8_lossy(&raw);
        for needle in ["Jane Smith", "supersecretdomain", "Notepad", "notepad.exe"] {
            assert!(!hay.contains(needle), "{needle} found in plain text");
        }
    }

    #[test]
    fn caps_drop_oldest() {
        let mut s = store();
        let now = Utc::now();
        let old = now - chrono::Duration::days(8);
        s.push_events("a", &[ev(0)], old).unwrap();
        s.push_events("a", &[ev(1), ev(2)], now).unwrap();
        for i in 0..25 {
            let shot = StoredShot {
                screenshot_id: format!("s{i}"),
                captured_local: now,
                offset_ms: None,
                app_name: "x".into(),
                width: 1,
                height: 1,
                jpeg_base64: "AA==".into(),
            };
            s.push_screenshot("a", &shot, now).unwrap();
        }
        let d = s.enforce_caps(now).unwrap();
        assert_eq!(d, Dropped { events: 1, screenshots: 5 });
        let left: Vec<String> = s.events_for("a", 10).unwrap().into_iter().map(|q| q.ev.event_id).collect();
        assert_eq!(left, vec!["e1", "e2"]);
        let shots = s.screenshots_for("a").unwrap();
        assert_eq!(shots.len(), 20);
        assert_eq!(shots[0].shot.screenshot_id, "s5");
    }

    #[test]
    fn sessions_round_trip_and_prune() {
        let s = store();
        let row = SessionRow {
            local_id: "L1".into(),
            server_id: None,
            work_location: "office".into(),
            started_local: Utc::now(),
            start_offset_ms: Some(-600_000),
            ended_local: None,
            end_offset_ms: None,
            end_reason: None,
            end_sent: false,
        };
        s.insert_session(&row).unwrap();
        s.set_server_id("L1", "srv").unwrap();
        s.end_session("L1", Utc::now(), None, "clock_out").unwrap();
        let got = s.session("L1").unwrap().unwrap();
        assert_eq!(got.server_id.as_deref(), Some("srv"));
        assert_eq!(got.end_reason.as_deref(), Some("clock_out"));
        s.prune_sessions().unwrap();
        assert!(s.session("L1").unwrap().is_some());
        s.mark_end_sent("L1").unwrap();
        s.prune_sessions().unwrap();
        assert!(s.session("L1").unwrap().is_none());
    }
}
