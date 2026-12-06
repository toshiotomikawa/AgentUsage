//! Claude Code subscription limits, read through the official Claude Code program.
//! `claude -p /usage` (no model turn) fetches the numbers and keeps them in that account's
//! `.claude.json`, from which only the limits and the account name are taken. The sign-in itself
//! is never read or changed here. One source per config folder (account).

use super::{Fetched, INACTIVE, Source, parse_time, read_limited};
use crate::config::Config;
use crate::hidden::RunError;
use crate::model::{Group, Provider, Window, email_local_part};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Seconds between reads: each one starts a process of about 300 MB.
const MIN_INTERVAL_SECS: u64 = 12 * 60;
const USAGE_ARGS: [&str; 6] = [
    "-p",
    "/usage",
    "--safe-mode",
    "--no-session-persistence",
    "--output-format",
    "json",
];
const STATUS_ARGS: [&str; 3] = ["auth", "status", "--json"];
/// Short enough that several accounts waiting their turn stay under the poller's stuck limit.
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
/// How old the stored numbers may be right after a run. Claude Code reuses a reading for a minute;
/// anything older means this run could not fetch one.
const MAX_AGE_SECS: i64 = 120;
/// `.claude.json` grows with the number of projects, past the cap for login files.
const MAX_STATE_FILE: u64 = 32 * 1024 * 1024;
/// Variables that would make the program answer for another sign-in than the folder's own.
const OVERRIDES: [&str; 8] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDECODE",
];

const NOT_FOUND: &str = "claude não encontrado";
/// The program gave no answer in time; says nothing about the account.
pub(super) const NO_ANSWER: &str = "claude não respondeu";
const SIGNED_OUT: &str = "login expirado — entre de novo no Claude Code";
const NO_SUBSCRIPTION: &str = "sem login por assinatura";
const SPENT: &str = "claude chamou o modelo — leitura parada";
const UNEXPECTED: &str = "resposta inesperada";
/// Signed in with a paid plan, but this run stored no fresh numbers: Claude Code's own usage
/// lookup was refused (HTTP 429 for the account's token, logged as `fetchUtilization: 429`),
/// failed or timed out, and it keeps the last numbers it got. Chat keeps working meanwhile.
pub(super) const NO_FRESH: &str = "claude não atualizou os números — tentando de novo";

/// Runs share one turn, so accounts never add their memory peaks together.
static TURN: Mutex<()> = Mutex::new(());

/// One account's config folder.
struct Folder {
    /// Value for `CLAUDE_CONFIG_DIR`; `None` for the home folder, which Claude Code uses unset.
    config_dir: Option<PathBuf>,
    /// Its `.claude.json`: inside the folder, or beside the home folder's `.claude`.
    state: PathBuf,
    /// Set if a run ever reached the model: no further runs, so no quota is spent again.
    stopped: AtomicBool,
}

pub fn sources(cfg: &Config) -> Vec<Source> {
    // (folder, canonical form, optional): folders found by name only are optional and hide when
    // unreadable.
    let mut dirs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    let mut add = |p: PathBuf, optional: bool| {
        let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
        // Only its presence is checked: it marks a folder that has signed in.
        if p.join(".credentials.json").is_file() && !dirs.iter().any(|(_, c, _)| c == &canon) {
            dirs.push((p, canon, optional));
        }
    };
    let env = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    if let Some(env) = &env {
        add(env.clone(), false);
    }
    for d in &cfg.claude_dirs {
        add(d.clone(), false);
    }
    let home = dirs::home_dir().unwrap_or_default();
    add(home.join(".claude"), false);
    if let Ok(entries) = std::fs::read_dir(&home) {
        let mut extra: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".claude-") || n.starts_with(".claude_"))
            })
            .collect();
        extra.sort();
        for p in extra {
            add(p, true);
        }
    }
    if dirs.is_empty() {
        // Still show the card, explaining it is not connected.
        let p = home.join(".claude");
        dirs.push((p.clone(), p, false));
    }

    dirs.into_iter()
        .map(|(dir, canon, optional)| {
            // Until a read succeeds the account is unknown, so name the folder instead.
            let account = dir
                .file_name()
                .map(|n| format!("~/{}", n.to_string_lossy()));
            let key = key(&dir);
            let folder = Arc::new(folder(dir, &canon, &home, env.as_deref()));
            Source {
                key,
                provider: Provider::Claude,
                fetch: Arc::new(move || {
                    fetch(&folder, Utc::now, |args, timeout| {
                        run_claude(&folder, args, timeout)
                    })
                }),
                min_interval: Some(MIN_INTERVAL_SECS),
                optional,
                // The window and the background copy share one reading instead of running the
                // program twice, and it shows at once on launch.
                remember: true,
                account,
            }
        })
        .collect()
}

/// A key that stays with the folder, whichever others are found before or after it: saved
/// readings and the user's switches go by it.
fn key(dir: &Path) -> String {
    let path: PathBuf = dir.components().collect();
    // FNV-1a: unlike the standard hasher, it gives the same value in every build.
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
        });
    format!("claude-{hash:016x}")
}

fn folder(dir: PathBuf, canon: &Path, home: &Path, env: Option<&Path>) -> Folder {
    // Also true before the folder exists, so a first sign-in made while the app runs is read.
    let same = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()) == canon;
    // Naming the home folder explicitly would move `.claude.json` inside it, so it stays unnamed
    // unless the user's own environment names it.
    if same(&home.join(".claude")) && !env.is_some_and(same) {
        Folder {
            config_dir: None,
            state: home.join(".claude.json"),
            stopped: AtomicBool::new(false),
        }
    } else {
        Folder {
            state: dir.join(".claude.json"),
            config_dir: Some(dir),
            stopped: AtomicBool::new(false),
        }
    }
}

/// Environment changes for the child; an empty value removes the variable.
fn child_env(config_dir: Option<&Path>) -> Vec<(&'static str, OsString)> {
    let mut env: Vec<(&'static str, OsString)> = vec![
        ("DISABLE_AUTOUPDATER", "1".into()),
        (
            "CLAUDE_CONFIG_DIR",
            config_dir.map_or_else(OsString::new, |d| d.as_os_str().to_os_string()),
        ),
    ];
    env.extend(OVERRIDES.iter().map(|name| (*name, OsString::new())));
    env
}

/// The installed program: the native installer's place first, then `PATH` (npm installs a `.cmd`).
fn find_claude() -> Option<OsString> {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let native = dirs::home_dir().map(|h| h.join(".local").join("bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    native
        .into_iter()
        .chain(std::env::split_paths(&path))
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
        .map(PathBuf::into_os_string)
}

fn run_claude(folder: &Folder, args: &[&str], timeout: Duration) -> Result<String, RunError> {
    let exe = find_claude().ok_or(RunError::NotFound)?;
    // An empty folder of our own, so no project's files are picked up.
    let cwd = dirs::data_local_dir()
        .map(|d| d.join("agent-usage").join("cache").join("claude"))
        .filter(|d| std::fs::create_dir_all(d).is_ok())
        .ok_or(RunError::Failed)?;
    let env = child_env(folder.config_dir.as_deref());
    let env: Vec<(&str, &OsStr)> = env.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
    // `auth status` exits with 1 when signed out and still prints its answer, which is read.
    crate::hidden::run(&exe, args, &cwd, timeout, &env, None).map(|out| out.stdout)
}

fn run_error(e: RunError) -> String {
    match e {
        RunError::NotFound => NOT_FOUND.into(),
        _ => NO_ANSWER.into(),
    }
}

fn fetch(
    folder: &Folder,
    now: impl Fn() -> DateTime<Utc>,
    run: impl Fn(&[&str], Duration) -> Result<String, RunError>,
) -> Result<Fetched, String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    if folder.stopped.load(Ordering::Acquire) {
        return Err(SPENT.into());
    }
    let out = run(&USAGE_ARGS, USAGE_TIMEOUT).map_err(run_error)?;
    let answer: Value = serde_json::from_str(out.trim()).map_err(|_| UNEXPECTED.to_string())?;
    // `/usage` is answered locally. A version that sent it to the model instead would spend quota
    // on every read.
    if answer.get("num_turns").and_then(Value::as_u64) != Some(0) {
        folder.stopped.store(true, Ordering::Release);
        return Err(SPENT.into());
    }
    let state = read_limited(&folder.state, MAX_STATE_FILE)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(reading) = state.and_then(|s| parse(&s, now())) {
        return Ok(reading);
    }
    // No fresh numbers: ask the program whether the folder is still signed in.
    let status = run(&STATUS_ARGS, STATUS_TIMEOUT).map_err(run_error)?;
    Err(why_no_numbers(&status).into())
}

/// The limits stored by the run just made, if they are fresh and belong to the signed-in account.
fn parse(state: &Value, now: DateTime<Utc>) -> Option<Fetched> {
    let account = state.pointer("/oauthAccount/accountUuid")?.as_str()?;
    let cache = state.get("cachedUsageUtilization")?;
    if cache.get("accountUuid")?.as_str()? != account {
        return None;
    }
    let age = now.timestamp_millis() - cache.get("fetchedAtMs")?.as_i64()?;
    if !(-MAX_AGE_SECS * 1000..=MAX_AGE_SECS * 1000).contains(&age) {
        return None;
    }
    let limits = cache.get("utilization")?;
    let mut windows = Vec::new();
    for (key, label, mins) in [
        ("five_hour", "5 horas", 300),
        ("seven_day", "Semanal", 10_080),
    ] {
        let Some(w) = limits.get(key) else { continue };
        let Some(used) = w.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        let reset = w.get("resets_at").and_then(parse_time);
        windows.push(
            Window::new(label, 1.0 - used as f32 / 100.0)
                .resets(reset)
                .length_mins(mins),
        );
    }
    if windows.is_empty() {
        return None;
    }
    Some(Fetched {
        groups: vec![Group {
            note: None,
            name: String::new(),
            windows,
        }],
        account: state
            .pointer("/oauthAccount/emailAddress")
            .and_then(Value::as_str)
            .map(email_local_part),
        title: None,
    })
}

/// Reason shown when a run left no fresh numbers, from `claude auth status --json`.
fn why_no_numbers(status: &str) -> &'static str {
    let Ok(v) = serde_json::from_str::<Value>(status.trim()) else {
        return UNEXPECTED;
    };
    match v.get("loggedIn").and_then(Value::as_bool) {
        Some(false) => SIGNED_OUT,
        Some(true) if v.get("authMethod").and_then(Value::as_str) != Some("claude.ai") => {
            NO_SUBSCRIPTION
        }
        // A claude.ai sign-in whose paid plan is gone reports its plan type as null.
        Some(true) if v.get("subscriptionType").is_some_and(Value::is_null) => INACTIVE,
        // Signed in with a plan: the program could not fetch numbers (told to wait, offline), so
        // the next read tries again.
        Some(true) => NO_FRESH,
        None => UNEXPECTED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    const OK_RUN: &str = r#"{"type":"result","num_turns":0,"result":"..."}"#;

    fn state(now: DateTime<Utc>) -> Value {
        json!({
            "oauthAccount": {"accountUuid": "u1", "emailAddress": "ana@example.com"},
            "cachedUsageUtilization": {
                "accountUuid": "u1",
                "fetchedAtMs": now.timestamp_millis(),
                "utilization": {
                    "five_hour": {"utilization": 39, "resets_at": "2030-01-01T08:40:00.5+00:00"},
                    "seven_day": {"utilization": 26.0, "resets_at": null},
                    "seven_day_opus": null,
                }
            }
        })
    }

    fn folder_with(name: &str, state: Option<&Value>) -> Folder {
        let path = std::env::temp_dir().join(format!(
            "agent-usage-claude-test-{}-{name}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        if let Some(v) = state {
            std::fs::write(&path, v.to_string()).unwrap();
        }
        Folder {
            config_dir: None,
            state: path,
            stopped: AtomicBool::new(false),
        }
    }

    /// Runs `fetch` with canned answers and returns the commands it asked for.
    fn read(folder: &Folder, usage: &str, status: &str) -> (Result<Fetched, String>, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let result = fetch(folder, Utc::now, |args, _| {
            asked.borrow_mut().push(args[0].to_string());
            Ok(if args[0] == "-p" { usage } else { status }.to_string())
        });
        (result, asked.into_inner())
    }

    /// Reads every real Claude folder through the installed program (no model turn); prints only
    /// the outcome. Run with `cargo test -- --ignored claude`.
    #[test]
    #[ignore]
    fn live_usage() {
        let mut failed = 0;
        for (i, src) in sources(&Config::default()).iter().enumerate() {
            let started = std::time::Instant::now();
            let r = (src.fetch)();
            // Numbered, not named: folder names can identify a person.
            let outcome = match &r {
                Ok(f) => f.groups[0]
                    .windows
                    .iter()
                    .map(|w| {
                        format!(
                            "{} {:.0}% left, resets {:?}",
                            w.label,
                            w.remaining * 100.0,
                            w.resets_at
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
                Err(e) => e.clone(),
            };
            println!(
                "account {}: {outcome} ({:.1} s)",
                i + 1,
                started.elapsed().as_secs_f32()
            );
            failed += r.is_err() as usize;
        }
        assert_eq!(failed, 0, "{failed} account(s) without numbers");
    }

    #[test]
    fn reads_the_stored_limits() {
        let now = Utc::now();
        let f = parse(&state(now), now).unwrap();
        assert_eq!(f.account.as_deref(), Some("ana"));
        let w = &f.groups[0].windows;
        assert_eq!(w.len(), 2);
        assert!((w[0].remaining - 0.61).abs() < 1e-4);
        assert!(w[0].resets_at.is_some() && w[1].resets_at.is_none());
        assert_eq!(w[1].length, Some(Duration::from_secs(10_080 * 60)));
    }

    #[test]
    fn rejects_old_or_foreign_numbers() {
        let now = Utc::now();
        let later = now + chrono::Duration::seconds(MAX_AGE_SECS + 1);
        assert!(parse(&state(now), later).is_none());
        let mut other = state(now);
        other["cachedUsageUtilization"]["accountUuid"] = json!("u2");
        assert!(parse(&other, now).is_none());
        // Signed out: the account entry is gone, whatever numbers are left behind.
        let mut gone = state(now);
        gone.as_object_mut().unwrap().remove("oauthAccount");
        assert!(parse(&gone, now).is_none());
    }

    #[test]
    fn fresh_numbers_need_one_run() {
        let folder = folder_with("fresh", Some(&state(Utc::now())));
        let (result, asked) = read(&folder, OK_RUN, "");
        assert!(result.is_ok());
        assert_eq!(asked, ["-p"]);
        let _ = std::fs::remove_file(&folder.state);
    }

    #[test]
    fn no_numbers_are_explained_by_the_sign_in() {
        let folder = folder_with("none", None);
        for (status, expected) in [
            (r#"{"loggedIn":false,"authMethod":"none"}"#, SIGNED_OUT),
            (
                r#"{"loggedIn":true,"authMethod":"api_key"}"#,
                NO_SUBSCRIPTION,
            ),
            (r#"{"loggedIn":true,"authMethod":"claude.ai"}"#, NO_FRESH),
            (
                r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":null}"#,
                INACTIVE,
            ),
            (
                r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max"}"#,
                NO_FRESH,
            ),
            ("not json", UNEXPECTED),
        ] {
            let (result, asked) = read(&folder, OK_RUN, status);
            assert_eq!(result.err().as_deref(), Some(expected));
            assert_eq!(asked, ["-p", "auth"]);
        }
        assert!(super::super::is_transient(UNEXPECTED));
        assert!(super::super::is_transient(NO_ANSWER));
        assert!(super::super::is_transient(NO_FRESH));
        assert!(!super::super::is_transient(SIGNED_OUT));
        assert!(!super::super::is_transient(INACTIVE));
    }

    /// 06/12/2026, Claude Code 2.1.337, a Pro account whose chat worked: `/usage` ran locally
    /// (`num_turns` 0) but the usage lookup got 429, so `.claude.json` kept a reading hours old
    /// beside a good sign-in. Shapes as captured, identifiers made up.
    #[test]
    fn a_refused_usage_lookup_is_not_an_unexpected_answer() {
        let now = Utc::now();
        let mut stale = state(now - chrono::Duration::hours(6));
        stale["cachedUsageUtilization"]["utilization"]["five_hour"] = json!({
            "utilization": 4, "utilization_precise": 3.5,
            "resets_at": "2026-12-06T13:29:59.663801+00:00",
            "limit_dollars": null, "used_dollars": null, "remaining_dollars": null,
            "locked_reason": null
        });
        stale["oauthAccount"]["billingType"] = json!("stripe_subscription");
        let status = json!({
            "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
            "email": "ana@example.com", "subscriptionType": "pro", "planTier": "pro",
            "storedClaudeAiLogin": true
        })
        .to_string();
        let folder = folder_with("refused", Some(&stale));
        let (result, asked) = read(&folder, OK_RUN, &status);
        assert_eq!(result.err().as_deref(), Some(NO_FRESH));
        assert_eq!(asked, ["-p", "auth"]);
        // A later read tries again: nothing stopped this folder.
        assert!(!folder.stopped.load(Ordering::Acquire));
        let _ = std::fs::remove_file(&folder.state);
    }

    #[test]
    fn a_folder_keeps_its_key() {
        let home = Path::new("home");
        let one = key(&home.join(".claude-one"));
        assert_eq!(one, key(&home.join(".claude-one").join("")));
        assert_ne!(one, key(&home.join(".claude-two")));
        // The cache keeps only letters, digits and hyphens of a key.
        assert!(one.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn a_model_turn_stops_all_further_runs() {
        for (i, answer) in [r#"{"num_turns":1}"#, r#"{"result":"no count"}"#]
            .into_iter()
            .enumerate()
        {
            let folder = folder_with(&format!("spent{i}"), Some(&state(Utc::now())));
            assert_eq!(read(&folder, answer, "").0.err().as_deref(), Some(SPENT));
            let (result, asked) = read(&folder, OK_RUN, "");
            assert_eq!(result.err().as_deref(), Some(SPENT));
            assert!(asked.is_empty());
            let _ = std::fs::remove_file(&folder.state);
        }
    }

    #[test]
    fn only_other_folders_are_named_to_the_program() {
        let home = std::env::temp_dir().join(format!("agent-usage-home-{}", std::process::id()));
        let (main, second) = (home.join(".claude"), home.join(".claude-two"));
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let canon = |p: &Path| p.canonicalize().unwrap();

        // Not there yet: still the home folder, which Claude Code uses unset.
        let new = std::env::temp_dir().join("agent-usage-no-such-home");
        let missing = new.join(".claude");
        let f = folder(missing.clone(), &missing, &new, None);
        assert_eq!(f.config_dir, None);

        let f = folder(main.clone(), &canon(&main), &home, None);
        assert_eq!(f.config_dir, None);
        assert_eq!(f.state, home.join(".claude.json"));
        let f = folder(main.clone(), &canon(&main), &home, Some(&main));
        assert_eq!(f.state, main.join(".claude.json"));
        let f = folder(second.clone(), &canon(&second), &home, None);
        assert_eq!(f.config_dir.as_deref(), Some(second.as_path()));
        assert_eq!(f.state, second.join(".claude.json"));

        // The home folder's run drops an inherited folder variable.
        let env = child_env(None);
        assert!(env.contains(&("CLAUDE_CONFIG_DIR", OsString::new())));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
