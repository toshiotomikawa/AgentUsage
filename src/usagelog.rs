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
pub(crate) struct FileLock(PathBuf);

impl FileLock {
    pub(crate) fn take(p: &Path) -> std::io::Result<Self> {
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
            id: None,
            plan: None,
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

#[cfg(test)]
mod replay_tests {
    //! Event replays on a fake clock, checked on the window, the phone snapshot and this log.
    use super::write;
    use crate::model::{Provider, Window};
    use crate::poller::replay::{Ev, at, five, group, run, source, week};
    use crate::providers::{Fetched, Source};
    use chrono::{DateTime, Utc};
    use serde_json::Value;
    use std::path::PathBuf;

    /// A usage log in its own folder, removed when the test ends.
    struct Log {
        dir: PathBuf,
        seen: usize,
    }

    impl Log {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("au-replay-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self { dir, seen: 0 }
        }

        /// Writes one good reading as the app does, and returns the lines it added.
        fn hook(&mut self) -> impl FnMut(&Source, &Fetched, DateTime<Utc>) -> Vec<Value> + '_ {
            |src, f, now| {
                let account = f.account.as_deref().or(src.account.as_deref());
                write(&self.dir, src.provider, account, f, now).unwrap();
                let all: Vec<Value> = std::fs::read_to_string(self.dir.join("usage-log.jsonl"))
                    .unwrap_or_default()
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                let new = all[self.seen..].to_vec();
                self.seen = all.len();
                new
            }
        }
    }

    impl Drop for Log {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_failed_read_just_before_a_reset_keeps_old_numbers_until_the_reset_then_waits() {
        let reset = at(300);
        let mut log = Log::new("fail-before-reset");
        let f = run(
            &[source("codex", Provider::Codex, None)],
            vec![
                (
                    at(0),
                    Ev::Read(
                        "codex",
                        vec![group(
                            "",
                            vec![five(0.30, Some(reset)), week(0.60, Some(at(4000)))],
                        )],
                    ),
                ),
                (at(298), Ev::Fail("codex", "sem conexão".into())),
                (at(301), Ev::Tick),
                (
                    at(302),
                    Ev::Read(
                        "codex",
                        vec![group(
                            "",
                            vec![five(1.0, Some(at(602))), week(0.58, Some(at(4000)))],
                        )],
                    ),
                ),
            ],
            log.hook(),
        );
        // A good read: everything as it came.
        assert_eq!(
            f[0].bars("codex"),
            ["5 horas=0.30/warning", "Semanal=0.60/ok"]
        );
        assert_eq!(f[0].card("codex").note, None);
        assert_eq!(
            f[0].phone_bars("codex"),
            ["5 horas=0.30 resets+300m", "Semanal=0.60 resets+4000m"]
        );
        assert!(!f[0].phone("codex").failed);
        assert_eq!(f[0].log, ["/5 hours=0.30", "/Weekly=0.60"]);
        // Two minutes before the reset the read fails: the old numbers stay, marked with their age.
        let card = f[1].card("codex");
        assert_eq!(f[1].bars("codex"), ["5 horas=0.30/ok", "Semanal=0.60/ok"]);
        assert_eq!(card.note.as_deref(), Some("há 4h 58m"));
        assert_eq!(card.error.as_deref(), Some("sem conexão"));
        let phone = f[1].phone("codex");
        assert_eq!((phone.state.as_str(), phone.failed), ("ok", true));
        assert_eq!(phone.message.as_deref(), Some("sem conexão"));
        assert_eq!(phone.age_secs, Some(298 * 60));
        assert_eq!(
            f[1].phone_bars("codex"),
            ["5 horas=0.30 resets+2m", "Semanal=0.60 resets+3702m"]
        );
        assert!(f[1].reread.is_empty());
        // Past the reset the old 30% must not pass for the new quota: the bar waits for a read,
        // has no ring, is not sent to the phone, and the poller asks again at once.
        assert_eq!(f[2].bars("codex"), ["5 horas=awaiting", "Semanal=0.60/ok"]);
        assert_eq!(f[2].card("codex").rings[0], None);
        assert_eq!(
            f[2].card("codex").rings[1].as_deref(),
            Some("Semanal=0.60/ok")
        );
        assert_eq!(f[2].card("codex").note.as_deref(), Some("há 5h 1m"));
        assert_eq!(f[2].phone_bars("codex"), ["Semanal=0.60 resets+3699m"]);
        assert!(f[2].phone("codex").failed);
        assert_eq!(f[2].reread, ["codex"]);
        // The next good read replaces everything and clears the failure.
        let card = f[3].card("codex");
        assert_eq!(f[3].bars("codex"), ["5 horas=1.00/ok", "Semanal=0.58/ok"]);
        assert!(card.note.is_none() && card.error.is_none());
        assert!(!f[3].phone("codex").failed && f[3].phone("codex").message.is_none());
        assert_eq!(f[3].log, ["/5 hours=1.00", "/Weekly=0.58"]);
        assert!(f[3].reread.is_empty());
    }

    #[test]
    fn a_pool_whose_week_is_spent_shows_its_full_five_hour_bar_as_off_until_the_week_renews() {
        let renews = at(120);
        let spent = || {
            vec![group(
                "Pool",
                vec![five(1.0, None).off(), week(0.0, Some(renews))],
            )]
        };
        let mut log = Log::new("spent-pool");
        let f = run(
            &[source("agy", Provider::Antigravity, None)],
            vec![
                (at(0), Ev::Read("agy", spent())),
                (at(60), Ev::Read("agy", spent())),
                (at(115), Ev::Fail("agy", "agy não respondeu".into())),
                (at(121), Ev::Tick),
                (
                    at(123),
                    Ev::Read(
                        "agy",
                        vec![group(
                            "Pool",
                            vec![five(1.0, Some(at(423))), week(1.0, Some(at(123 + 10_080)))],
                        )],
                    ),
                ),
            ],
            log.hook(),
        );
        // The vendor reports the five-hour bar full, but it cannot be used: off, never 100%,
        // and only the spent week counts for the rings.
        assert_eq!(f[0].bars("agy"), ["5 horas=off", "Semanal=0.00/empty"]);
        assert_eq!(
            f[0].card("agy").rings,
            [None, Some("Semanal=0.00/empty".into()), None]
        );
        assert_eq!(
            f[0].phone_bars("agy"),
            ["5 horas=0.00 off", "Semanal=0.00 resets+120m"]
        );
        assert_eq!(f[0].log, ["Pool/5 hours=0.00 off", "Pool/Weekly=0.00"]);
        // The same reading again writes nothing.
        // A failed read before the renewal keeps it all, with its age.
        assert_eq!(f[2].bars("agy"), ["5 horas=off", "Semanal=0.00/empty"]);
        assert_eq!(f[2].card("agy").note.as_deref(), Some("há 55 min"));
        // Once the week renews, neither the spent week nor the switched-off bar is true any
        // more, and nothing was read since: only the reason is left, and a new read is due.
        let card = f[3].card("agy");
        assert_eq!(card.state, "unavailable: agy não respondeu");
        assert!(card.groups.is_empty() && card.note.is_none() && card.error.is_none());
        let phone = f[3].phone("agy");
        assert_eq!(phone.state, "unavailable");
        assert_eq!(phone.message.as_deref(), Some("agy não respondeu"));
        assert!(phone.groups.is_empty() && !phone.failed);
        assert_eq!(f[3].reread, ["agy"]);
        // The renewed pool: both bars full and usable, and the log says the bar is back on.
        assert_eq!(f[4].bars("agy"), ["5 horas=1.00/ok", "Semanal=1.00/ok"]);
        assert_eq!(
            f[4].phone_bars("agy"),
            ["5 horas=1.00 resets+300m", "Semanal=1.00 resets+10080m"]
        );
        assert_eq!(f[4].log, ["Pool/5 hours=1.00", "Pool/Weekly=1.00"]);
    }

    #[test]
    fn a_hidden_card_comes_back_with_the_numbers_read_after_its_limit_renewed() {
        let renews = at(200);
        let month = || {
            vec![group(
                "",
                vec![
                    Window::new("Mensal", 0.7)
                        .length_mins(43_200)
                        .resets(Some(at(20_000))),
                ],
            )]
        };
        let mut log = Log::new("hidden-returns");
        let f = run(
            &[
                source("codex", Provider::Codex, None),
                source("cursor", Provider::Cursor, None),
            ],
            vec![
                (
                    at(0),
                    Ev::Read("codex", vec![group("", vec![week(0.0, Some(renews))])]),
                ),
                (at(0), Ev::Read("cursor", month())),
                (at(10), Ev::Hide("codex")),
                (
                    at(201),
                    Ev::Read(
                        "codex",
                        vec![group("", vec![week(1.0, Some(at(201 + 10_080)))])],
                    ),
                ),
                (at(205), Ev::Unhide("codex")),
            ],
            log.hook(),
        );
        assert_eq!(f[1].keys(), ["codex", "cursor"]);
        assert_eq!(f[1].bars("codex"), ["Semanal=0.00/empty"]);
        // Hidden: gone from the window and from the phone.
        assert_eq!(f[2].keys(), ["cursor"]);
        assert_eq!(f[2].phone_keys(), ["cursor"]);
        // Still read while hidden, and the log keeps every change.
        assert_eq!(f[3].keys(), ["cursor"]);
        assert_eq!(f[3].phone_keys(), ["cursor"]);
        assert_eq!(f[3].log, ["/Weekly=1.00"]);
        // Shown again: the renewed week, not the spent one, and nothing marked old.
        assert_eq!(f[4].keys(), ["codex", "cursor"]);
        assert_eq!(f[4].bars("codex"), ["Semanal=1.00/ok"]);
        assert!(f[4].card("codex").note.is_none());
        assert_eq!(f[4].phone_bars("codex"), ["Semanal=1.00 resets+10076m"]);
        assert!(!f[4].phone("codex").failed);
        assert_eq!(f[4].phone("codex").age_secs, Some(4 * 60));
    }

    #[test]
    fn twin_folders_of_one_account_show_once_with_the_newest_reading() {
        let mut log = Log::new("twins");
        let f = run(
            &[
                source("c1", Provider::Claude, Some("account-1")),
                source("c2", Provider::Claude, Some("account-1")),
            ],
            vec![
                (
                    at(0),
                    Ev::Read("c1", vec![group("", vec![five(0.50, Some(at(200)))])]),
                ),
                (
                    at(5),
                    Ev::Read("c2", vec![group("", vec![five(0.40, Some(at(200)))])]),
                ),
                (at(10), Ev::Fail("c1", "sem conexão".into())),
            ],
            log.hook(),
        );
        for frame in &f {
            assert_eq!(frame.keys(), ["claude"]);
            assert_eq!(frame.phone_keys(), ["claude"]);
            assert_eq!(frame.card("claude").groups.len(), 1);
            // A single account needs no name on its group.
            assert_eq!(frame.card("claude").groups[0].name, "");
        }
        assert_eq!(f[0].bars("claude"), ["5 horas=0.50/warning"]);
        assert_eq!(f[0].log, ["/5 hours=0.50"]);
        // The newer folder answers for the account.
        assert_eq!(f[1].bars("claude"), ["5 horas=0.40/warning"]);
        assert_eq!(
            f[1].card("claude").rings[0].as_deref(),
            Some("5 horas=0.40/warning")
        );
        assert_eq!(f[1].log, ["/5 hours=0.40"]);
        // The older folder failing changes nothing: the newer reading still stands, unmarked.
        let g = &f[2].card("claude").groups[0];
        assert_eq!(g.bars, ["5 horas=0.40/warning"]);
        assert!(g.note.is_none() && g.tip.is_none());
        assert!(!f[2].phone("claude").failed);
        assert_eq!(f[2].phone_bars("claude"), ["5 horas=0.40 resets+190m"]);
    }

    #[test]
    fn a_failed_account_on_the_merged_card_is_marked_on_its_own_group() {
        let why = "serviço respondeu 500";
        let mut log = Log::new("two-accounts");
        let f = run(
            &[
                source("a", Provider::Claude, Some("account-1")),
                source("b", Provider::Claude, Some("account-2")),
            ],
            vec![
                (
                    at(0),
                    Ev::Read(
                        "a",
                        vec![group(
                            "",
                            vec![five(0.6, Some(at(400))), week(0.7, Some(at(5000)))],
                        )],
                    ),
                ),
                (
                    at(0),
                    Ev::Read("b", vec![group("", vec![five(0.2, Some(at(100)))])]),
                ),
                (
                    at(85),
                    Ev::Read(
                        "a",
                        vec![group(
                            "",
                            vec![five(0.6, Some(at(400))), week(0.7, Some(at(5000)))],
                        )],
                    ),
                ),
                (at(90), Ev::Fail("b", why.into())),
                (at(101), Ev::Tick),
            ],
            log.hook(),
        );
        assert_eq!(f[1].log, ["/5 hours=0.20"]);
        let names = |i: usize| -> Vec<String> {
            f[i].card("claude")
                .groups
                .iter()
                .map(|g| g.name.clone())
                .collect()
        };
        assert_eq!(names(3), ["account-1", "account-2"]);
        let groups = &f[3].card("claude").groups;
        assert!(groups[0].note.is_none() && groups[0].tip.is_none());
        assert_eq!(groups[1].note.as_deref(), Some("há 1h 30m"));
        assert_eq!(groups[1].tip.as_deref(), Some(why));
        assert_eq!(groups[1].bars, ["5 horas=0.20/ok"]);
        // The card itself carries no failure; the phone flags it from the group.
        assert!(f[3].card("claude").error.is_none());
        let phone = f[3].phone("claude");
        assert!(phone.failed);
        assert!(!phone.groups[0].failed && phone.groups[1].failed);
        assert_eq!(phone.groups[1].message.as_deref(), Some(why));
        assert_eq!(phone.groups[1].name, "account-2");
        assert_eq!(phone.groups[1].bars, ["5 horas=0.20 resets+10m"]);
        // Its only window reset with nothing read since: the group keeps its place, with the
        // reason in place of numbers, and it is read again at once.
        assert_eq!(names(4), ["account-1", "account-2"]);
        let groups = &f[4].card("claude").groups;
        assert!(groups[1].bars.is_empty());
        assert_eq!(groups[1].note.as_deref(), Some(why));
        assert_eq!(groups[0].bars, ["5 horas=0.60/warning", "Semanal=0.70/ok"]);
        let phone = f[4].phone("claude");
        assert!(phone.groups[1].failed && phone.groups[1].bars.is_empty());
        assert_eq!(f[4].reread, ["b"]);
        assert!(f[2].log.is_empty());
    }

    #[test]
    fn readings_show_their_age_after_15_minutes_and_merged_ones_say_stale_after_25() {
        let month = || {
            vec![group(
                "",
                vec![
                    Window::new("Mensal", 0.5)
                        .length_mins(43_200)
                        .resets(Some(at(22_000))),
                ],
            )]
        };
        let f = run(
            &[
                source("codex", Provider::Codex, None),
                source("c", Provider::Claude, Some("account-1")),
            ],
            vec![
                (at(0), Ev::Read("codex", month())),
                (at(0), Ev::Read("c", month())),
                (at(14), Ev::Tick),
                (at(15), Ev::Tick),
                (at(24), Ev::Tick),
                (at(25), Ev::Tick),
            ],
            crate::poller::replay::no_log,
        );
        let codex = |i: usize| f[i].card("codex").note.clone();
        let merged = |i: usize| f[i].card("claude").groups[0].note.clone();
        assert_eq!(codex(2), None);
        assert_eq!(codex(3).as_deref(), Some("há 15 min"));
        assert_eq!(codex(5).as_deref(), Some("há 25 min"));
        assert_eq!(f[3].phone("codex").note.as_deref(), Some("há 15 min"));
        // The merged card has its own, longer rule, said on its group.
        assert_eq!(merged(3), None);
        assert_eq!(merged(4), None);
        assert_eq!(merged(5).as_deref(), Some(crate::model::STALE));
        assert!(f[5].card("claude").note.is_none());
        assert_eq!(
            f[5].phone("claude").groups[0].note.as_deref(),
            Some(crate::model::STALE)
        );
        // Old is not failed: numbers stay, nothing flagged.
        assert!(!f[5].phone("claude").failed && !f[5].phone("codex").failed);
        assert_eq!(f[5].bars("codex"), ["Mensal=0.50/ok"]);
    }

    #[test]
    fn an_account_without_a_subscription_hides_until_turned_on_or_read_again() {
        let inactive = crate::providers::INACTIVE;
        let mut log = Log::new("inactive");
        let f = run(
            &[source("codex", Provider::Codex, None)],
            vec![
                (
                    at(0),
                    Ev::Read("codex", vec![group("", vec![week(0.4, Some(at(5000)))])]),
                ),
                (at(10), Ev::Fail("codex", inactive.into())),
                (
                    at(20),
                    Ev::Fail("codex", crate::providers::status_error(429)),
                ),
                (at(30), Ev::TurnOn("codex", "codex")),
                (
                    at(40),
                    Ev::Read("codex", vec![group("", vec![week(0.9, Some(at(5000)))])]),
                ),
            ],
            log.hook(),
        );
        assert_eq!(f[0].keys(), ["codex"]);
        // Hidden everywhere, and a passing failure does not bring it back.
        for i in [1, 2] {
            assert!(
                f[i].keys().is_empty() && f[i].phone_keys().is_empty(),
                "{i}"
            );
        }
        // Turned back on: no numbers, only why.
        assert_eq!(f[3].card("codex").state, format!("unavailable: {inactive}"));
        assert!(f[3].card("codex").groups.is_empty());
        assert_eq!(f[3].phone("codex").state, "unavailable");
        assert_eq!(f[3].phone("codex").message.as_deref(), Some(inactive));
        // Read again: its numbers are back, and logged.
        assert_eq!(f[4].bars("codex"), ["Semanal=0.90/ok"]);
        assert_eq!(f[4].phone_bars("codex"), ["Semanal=0.90 resets+4960m"]);
        assert_eq!(f[4].log, ["/Weekly=0.90"]);
    }

    #[test]
    fn a_full_untouched_window_survives_its_reset_but_a_used_one_waits_for_a_read() {
        let mut log = Log::new("idle-reset");
        let f = run(
            &[source("codex", Provider::Codex, None)],
            vec![
                (
                    at(0),
                    Ev::Read(
                        "codex",
                        vec![
                            group("full", vec![five(1.0, Some(at(300)))]),
                            group(
                                "used",
                                vec![five(0.99, Some(at(300))), week(0.5, Some(at(5000)))],
                            ),
                        ],
                    ),
                ),
                (at(100), Ev::Fail("codex", "sem conexão".into())),
                (at(301), Ev::Tick),
            ],
            log.hook(),
        );
        let card = f[2].card("codex");
        assert_eq!(card.groups[0].bars, ["5 horas=1.00/ok"]);
        assert_eq!(card.groups[1].bars, ["5 horas=awaiting", "Semanal=0.50/ok"]);
        let phone = f[2].phone("codex");
        assert_eq!(phone.groups[0].bars, ["5 horas=1.00 resets+-1m"]);
        assert_eq!(phone.groups[1].bars, ["Semanal=0.50 resets+4699m"]);
        // Before the reset both were shown as read.
        assert_eq!(
            f[1].card("codex").groups[1].bars,
            ["5 horas=0.99/ok", "Semanal=0.50/ok"]
        );
        assert_eq!(
            f[0].log,
            ["full/5 hours=1.00", "used/5 hours=0.99", "used/Weekly=0.50"]
        );
    }

    #[test]
    fn a_passed_reset_is_read_again_at_once_only_within_its_grace() {
        let reset = at(300);
        let secs = chrono::Duration::seconds;
        let f = run(
            &[source("codex", Provider::Codex, None)],
            vec![
                (
                    at(0),
                    Ev::Read("codex", vec![group("", vec![five(0.3, Some(reset))])]),
                ),
                (at(299), Ev::Fail("codex", "sem conexão".into())),
                (reset + secs(10), Ev::Tick),
                (reset + secs(40), Ev::Fail("codex", "sem conexão".into())),
                (reset + secs(50), Ev::Tick),
            ],
            crate::poller::replay::no_log,
        );
        assert!(f[1].reread.is_empty());
        assert_eq!(f[2].reread, ["codex"]);
        // Tried again after the grace and failed: the poller stops rushing, the bar keeps waiting.
        assert!(f[3].reread.is_empty() && f[4].reread.is_empty());
        assert_eq!(f[4].card("codex").state, "unavailable: sem conexão");
    }

    #[test]
    fn a_hidden_card_whose_limit_renewed_during_a_failure_comes_back_with_only_the_reason() {
        let mut log = Log::new("hidden-failed");
        let f = run(
            &[source("codex", Provider::Codex, None)],
            vec![
                (
                    at(0),
                    Ev::Read("codex", vec![group("", vec![week(0.0, Some(at(200)))])]),
                ),
                (at(10), Ev::Hide("codex")),
                (at(201), Ev::Fail("codex", "sem conexão".into())),
                (at(205), Ev::Unhide("codex")),
                (
                    at(206),
                    Ev::Read(
                        "codex",
                        vec![group("", vec![week(1.0, Some(at(206 + 10_080)))])],
                    ),
                ),
            ],
            log.hook(),
        );
        assert!(f[2].keys().is_empty() && f[2].phone_keys().is_empty());
        // The spent week is over and nothing was read since: not 0%, only the reason.
        assert_eq!(f[3].card("codex").state, "unavailable: sem conexão");
        assert_eq!(f[3].phone("codex").state, "unavailable");
        assert_eq!(f[3].phone("codex").message.as_deref(), Some("sem conexão"));
        assert_eq!(f[4].bars("codex"), ["Semanal=1.00/ok"]);
        assert_eq!(f[4].log, ["/Weekly=1.00"]);
    }
}

#[cfg(test)]
mod line_rule_tests {
    use super::*;

    fn last(left: i32, resets_at: Option<i64>) -> Last {
        Last { left, resets_at }
    }

    #[test]
    fn a_reset_time_counts_as_moved_from_ten_minutes_on() {
        let t = 1_930_000_000;
        assert!(same(&last(500, Some(t)), &last(500, Some(t + 599))));
        assert!(same(&last(500, Some(t + 599)), &last(500, Some(t))));
        assert!(!same(&last(500, Some(t)), &last(500, Some(t + 600))));
        assert!(!same(&last(500, Some(t)), &last(500, None)));
        assert!(same(&last(500, None), &last(500, None)));
        // One tenth of a percent is a change.
        assert!(!same(&last(500, Some(t)), &last(501, Some(t))));
    }

    #[test]
    fn full_windows_from_ninety_nine_and_a_half_percent_never_count_as_moved() {
        let t = 1_930_000_000;
        assert!(same(&last(995, Some(t)), &last(1000, Some(t + 86_400))));
        assert!(same(&last(1000, None), &last(995, Some(t))));
        assert!(!same(&last(994, Some(t)), &last(1000, Some(t + 86_400))));
        assert!(!same(&last(1000, Some(t)), &last(994, Some(t))));
    }
}
