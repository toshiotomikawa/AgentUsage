//! Opt-in local log of quota readings, off by default (menu: "Usage log").
//!
//! When on, each fresh reading appends one JSON line per window to
//! `<local data>/agent-usage/usage-log.jsonl`, but only when that window's share left or reset
//! time changed since the last line. Pairs of lines then show how much of a long window one
//! short window costs. Only percentages, reset times and labels are written; nothing leaves
//! the machine.

use crate::model::Provider;
use crate::providers::Fetched;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A reset time that moves by less than this is the same reset (some vendors send "now + left").
const RESET_SLACK_SECS: i64 = 600;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Last {
    /// Share left, in tenths of a percent.
    left: i32,
    resets_at: Option<i64>,
}

fn dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("agent-usage"))
}

/// Log a fresh reading, if the user turned the log on.
pub fn record(provider: Provider, account: Option<&str>, f: &Fetched) {
    // Tests run real fetches; they must never touch the user's own log.
    if cfg!(test) || !crate::prefs::Prefs::load().log_usage {
        return;
    }
    if let Some(d) = dir() {
        let _ = write(&d, provider, account, f, Utc::now());
    }
}

/// Append the windows that changed; returns how many lines were written.
fn write(
    dir: &Path,
    provider: Provider,
    account: Option<&str>,
    f: &Fetched,
    now: DateTime<Utc>,
) -> std::io::Result<usize> {
    // Fetches finish on their own threads; one writer at a time keeps lines and state whole.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir)?;
    // The window and the background copy may both be writing: one at a time across processes.
    let _file_lock = FileLock::take(&dir.join("usage-log.lock"))?;
    let state_path = dir.join("usage-log-state.json");
    let mut state: BTreeMap<String, Last> = crate::providers::read_small(&state_path)
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let en = crate::i18n::Lang::En;
    let mut lines = String::new();
    let mut n = 0;
    for g in &f.groups {
        for w in &g.windows {
            let key = format!(
                "{}|{}|{}|{}",
                provider.name(),
                account.unwrap_or(""),
                g.name,
                w.label
            );
            let now_last = Last {
                left: (w.remaining * 1000.0).round() as i32,
                resets_at: w.resets_at.map(|t| t.timestamp()),
            };
            if state.get(&key).is_some_and(|old| same(old, &now_last)) {
                continue;
            }
            let mut line = json!({
                "time": now.to_rfc3339(),
                "provider": provider.name(),
                "account": account,
                "plan": f.title,
                "group": en.data(&g.name),
                "window": en.data(&w.label),
                "remaining": now_last.left as f32 / 1000.0,
                "resets_at": w.resets_at.map(|t| t.to_rfc3339()),
                "length_secs": w.length.map(|d| d.as_secs()),
            });
            if w.off {
                line["off"] = true.into();
            }
            lines.push_str(&line.to_string());
            lines.push('\n');
            state.insert(key, now_last);
            n += 1;
        }
    }
    if n == 0 {
        return Ok(0);
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("usage-log.jsonl"))?
        .write_all(lines.as_bytes())?;
    let tmp = dir.join(format!("usage-log-state.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(&state).unwrap_or_default())?;
    std::fs::rename(&tmp, &state_path)?;
    Ok(n)
}

/// A lock file held while writing; one left by a copy that died is taken over after a while.
struct FileLock(PathBuf);

impl FileLock {
    fn take(p: &Path) -> std::io::Result<Self> {
        for _ in 0..40 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(p)
            {
                Ok(_) => return Ok(Self(p.to_path_buf())),
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
                Err(_) => {}
            }
            let stale = std::fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|a| a.as_secs() >= 10);
            if stale {
                let _ = std::fs::remove_file(p);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Full window: its reset time only slides with the clock until it is used, so it says nothing.
const FULL: i32 = 995;

fn same(a: &Last, b: &Last) -> bool {
    if a.left >= FULL && b.left >= FULL {
        return true;
    }
    let resets = match (a.resets_at, b.resets_at) {
        (Some(x), Some(y)) => (x - y).abs() < RESET_SLACK_SECS,
        (x, y) => x == y,
    };
    a.left == b.left && resets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, Window};
    use chrono::Duration as D;

    fn reading(left: f32, resets: DateTime<Utc>) -> Fetched {
        Fetched {
            groups: vec![Group {
                note: None,
                tip: None,
                name: "Claude".into(),
                windows: vec![
                    Window::new("5 horas", left)
                        .resets(Some(resets))
                        .length_mins(300),
                    Window::new("Semanal", 0.9).resets(Some(resets + D::days(3))),
                ],
            }],
            account: Some("ana".into()),
            title: Some("Max".into()),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("au-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn lines(d: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(d.join("usage-log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn only_changes_are_written() {
        let d = temp("changes");
        let now = Utc::now();
        let at = now + D::hours(2);
        assert_eq!(
            write(&d, Provider::Claude, Some("ana"), &reading(0.5, at), now).unwrap(),
            2
        );
        // Same numbers, and a reset time that only drifted: nothing new.
        let drift = at + D::seconds(30);
        assert_eq!(
            write(&d, Provider::Claude, Some("ana"), &reading(0.5, drift), now).unwrap(),
            0
        );
        // The 5-hour window moved; the weekly one did not.
        assert_eq!(
            write(&d, Provider::Claude, Some("ana"), &reading(0.4, at), now).unwrap(),
            1
        );
        let l = lines(&d);
        assert_eq!(l.len(), 3);
        assert_eq!(l[2]["window"], "5 hours");
        assert!((l[2]["remaining"].as_f64().unwrap() - 0.4).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_reset_is_written() {
        let d = temp("reset");
        let now = Utc::now();
        write(
            &d,
            Provider::Claude,
            None,
            &reading(0.5, now + D::hours(1)),
            now,
        )
        .unwrap();
        let n = write(
            &d,
            Provider::Claude,
            None,
            &reading(0.5, now + D::hours(6)),
            now,
        )
        .unwrap();
        assert_eq!(n, 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_idle_window_is_written_once() {
        let d = temp("idle");
        let now = Utc::now();
        assert_eq!(
            write(
                &d,
                Provider::Claude,
                None,
                &reading(1.0, now + D::hours(5)),
                now
            )
            .unwrap(),
            2
        );
        // Untouched, its reset keeps sliding with the clock: no new 5-hour line (the weekly
        // window's reset moves with it in this fixture, so that one is written).
        let later = now + D::hours(1);
        write(
            &d,
            Provider::Claude,
            None,
            &reading(1.0, later + D::hours(5)),
            later,
        )
        .unwrap();
        let five = lines(&d)
            .iter()
            .filter(|l| l["window"] == "5 hours")
            .count();
        assert_eq!(five, 1);
        assert!(!d.join("usage-log.lock").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lines_hold_no_secrets() {
        let d = temp("secrets");
        let now = Utc::now();
        write(&d, Provider::Claude, Some("ana"), &reading(0.5, now), now).unwrap();
        let text = std::fs::read_to_string(d.join("usage-log.jsonl"))
            .unwrap()
            .to_lowercase();
        assert!(!text.contains("token") && !text.contains("credential") && !text.contains("key"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn off_by_default() {
        assert!(!crate::prefs::Prefs::default().log_usage);
    }
}
