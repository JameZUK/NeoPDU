//! The event log on the flash, so it outlives pxd (a restart, an update, a reboot): `events.jsonl`, one
//! entry a line. New entries are appended within about a second (on JFFS2 an append is one small node,
//! not a rewrite), and the file is rewritten with the newest `KEEP` entries when it passes `COMPACT_AT`
//! lines. A torn last line (a power cut mid-append) is skipped when it's read.
use crate::model::LogEntry;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Entries kept: as many as the log holds in memory.
pub const KEEP: usize = crate::engine::LOG_CAP;
/// Lines before the file is rewritten with the newest `KEEP`.
const COMPACT_AT: usize = KEEP + KEEP / 2;

pub struct EventFile {
    path: PathBuf,
    lines: usize,
    /// The last write failed (reported once until one works again).
    failing: bool,
}

impl EventFile {
    /// Read the newest `KEEP` entries (oldest first).
    pub fn open(path: &Path) -> (Self, Vec<LogEntry>) {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut all: Vec<LogEntry> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let lines = text.lines().count();
        if all.len() > KEEP {
            all.drain(..all.len() - KEEP);
        }
        (
            Self {
                path: path.into(),
                lines,
                failing: false,
            },
            all,
        )
    }

    /// Append `new`; past `COMPACT_AT` lines, rewrite the file with `newest` (the log in memory) instead.
    pub fn save(&mut self, new: &[LogEntry], newest: impl FnOnce() -> Vec<LogEntry>) {
        if new.is_empty() {
            return;
        }
        let r = if self.lines + new.len() > COMPACT_AT {
            let keep = newest();
            let n = keep.len();
            crate::config::write_atomic(&self.path, &lines(&keep)).map(|()| self.lines = n)
        } else {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .and_then(|mut f| f.write_all(&lines(new)).and_then(|()| f.sync_data()))
                .map(|()| self.lines += new.len())
                .map_err(|e| format!("{}: {e}", self.path.display()))
        };
        match r {
            Ok(()) => self.failing = false,
            Err(e) if !self.failing => {
                eprintln!("pxd: event log not saved: {e}");
                self.failing = true;
            }
            Err(_) => {}
        }
    }
}

fn lines(entries: &[LogEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        if let Ok(j) = serde_json::to_vec(e) {
            out.extend_from_slice(&j);
            out.push(b'\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(i: usize) -> LogEntry {
        LogEntry {
            t: 1_796_600_000 + i as u64,
            kind: "switch".into(),
            outlet: Some(4),
            msg: format!("event {i}"),
            by: Some("test".into()),
        }
    }

    #[test]
    fn appends_survives_a_torn_line_and_compacts() {
        let dir = std::env::temp_dir().join(format!("pxd-eventlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("events.jsonl");
        let (mut f, old) = EventFile::open(&p);
        assert!(old.is_empty());
        let mut mem: Vec<LogEntry> = Vec::new();
        for i in 0..10 {
            mem.push(entry(i));
            f.save(&[entry(i)], || mem.clone());
        }
        // A power cut in the middle of an append.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(br#"{"t":1796600010,"kind":"sw"#)
            .unwrap();
        let (mut f, old) = EventFile::open(&p);
        assert_eq!(old.len(), 10);
        assert_eq!(old[9].msg, "event 9");
        // Past COMPACT_AT lines: rewritten with the newest KEEP.
        let mut mem = old;
        for i in 10..COMPACT_AT + 5 {
            mem.push(entry(i));
            if mem.len() > KEEP {
                mem.remove(0);
            }
            f.save(&[entry(i)], || mem.clone());
        }
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            text.lines().count() <= COMPACT_AT,
            "{}",
            text.lines().count()
        );
        let (_, back) = EventFile::open(&p);
        assert_eq!(back.len(), KEEP);
        assert_eq!(
            back.last().unwrap().msg,
            format!("event {}", COMPACT_AT + 4)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
