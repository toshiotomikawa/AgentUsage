//! Last good reading of every source, kept in `<local data dir>/agent-usage/cache/<key>.json`.
//! Every copy of the app (the window and the background one) reads it: the card shows at once
//! on launch and keeps showing it when a read fails, and a reading one copy made is reused by
//! the others instead of asking the vendor again (slow sources, `Source::remember`). A lease
//! file lets only one copy read a slow source at a time. Only percentages, reset times, labels
//! and the account name are stored, with a short fingerprint of the sign-in when the source can
//! tell it before reading (Codex): a reading made under another sign-in is not shown. A reading
//! that named its account also keeps that account's opaque id (`fit::opaque`), never the id itself.

use crate::model::{Group, Window};
use crate::providers::{parse_time, read_small};
use chrono::{DateTime, Duration as D, Utc};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

fn path(key: &str) -> Option<PathBuf> {
    let safe: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    dirs::data_local_dir().map(|d| {
        d.join("agent-usage")
            .join("cache")
            .join(format!("{safe}.json"))
    })
}

/// Saved reading of `key`, without the windows that have reset since it was read (their old
/// numbers would pass for the new quota). `None` when nothing is left, or when it was read under
/// another sign-in than `identity`. Tests never touch the user's own folder.
pub fn load(key: &str, identity: Option<&str>) -> Option<Stored> {
    if cfg!(test) {
        return None;
    }
    let text = read_small(&path(key)?)?;
    let v = serde_json::from_str(&text).ok()?;
    let (groups, at, account) = decode(&v, Utc::now(), identity)?;
    Some((groups, at, account, id_of(&v)))
}

/// A saved reading: groups, when it was read, and the account it belongs to.
pub type Saved = (Vec<Group>, DateTime<Utc>, Option<String>);

/// A saved reading as `load` gives it: `Saved`, and the opaque id of the account it was read
/// from (`Fetched::id`), if it named one.
pub type Stored = (Vec<Group>, DateTime<Utc>, Option<String>, Option<String>);

/// Save `groups` for `key`. Written even when unchanged: the time it was read is what tells the
/// other copies the reading is fresh.
pub fn save(key: &str, groups: &[Group], account: Option<&str>, id: Option<&str>) {
    if cfg!(test) {
        return;
    }
    let body = record(groups, account, id, Utc::now());
    let Some(path) = path(key) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Write then rename, so a reader (the window or the background copy) never sees half a file.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&tmp, body.to_string()).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// What is kept of a reading made under the account `id`. That id is also the sign-in `load`
/// compares: the one read, never the one found at launch, which may have changed since.
fn record(groups: &[Group], account: Option<&str>, id: Option<&str>, now: DateTime<Utc>) -> Value {
    with_id(encode(groups, account, id, now), id)
}

/// The right to read a source; the lease file goes away when this is dropped.
pub struct Lease(Option<PathBuf>);

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Take the lease on `key`, unless another copy holds it. A lease older than `ttl` belongs to a
/// copy that died mid-read and is taken over. Without a data folder there is nothing to share.
pub fn lease(key: &str, ttl: Duration) -> Option<Lease> {
    let Some(p) = path(key).map(|p| p.with_extension("lease")) else {
        return Some(Lease(None));
    };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    for _ in 0..2 {
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p);
        if opened.is_ok() {
            return Some(Lease(Some(p)));
        }
        let age = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a < ttl) {
            return None;
        }
        let _ = std::fs::remove_file(&p);
    }
    None
}

fn encode(
    groups: &[Group],
    account: Option<&str>,
    identity: Option<&str>,
    now: DateTime<Utc>,
) -> Value {
    json!({
        "saved_at": now.to_rfc3339(),
        "account": account,
        "identity": identity,
        "groups": groups.iter().map(|g| json!({
            "name": g.name,
            "windows": g.windows.iter().map(|w| json!({
                "label": w.label,
                "remaining": w.remaining,
                "resets_at": w.resets_at.map(|t| t.to_rfc3339()),
                "length_secs": w.length.map(|d| d.as_secs()),
                "off": w.off,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// `v` with the opaque id of the account it was read from.
fn with_id(mut v: Value, id: Option<&str>) -> Value {
    if let (Some(o), Some(id)) = (v.as_object_mut(), id) {
        o.insert("id".into(), json!(id));
    }
    v
}

/// The opaque account id kept with a saved reading; none in files written before it was kept.
fn id_of(v: &Value) -> Option<String> {
    v.get("id").and_then(Value::as_str).map(str::to_string)
}

fn decode(v: &Value, now: DateTime<Utc>, identity: Option<&str>) -> Option<Saved> {
    let saved = parse_time(v.get("saved_at")?)?;
    if saved > now + D::minutes(5) {
        return None;
    }
    // Known sign-in now: only a reading made under the same one counts (an older file that
    // recorded none is not trusted).
    if identity.is_some() && v.get("identity").and_then(Value::as_str) != identity {
        return None;
    }
    let mut groups = Vec::new();
    for g in v.get("groups")?.as_array()? {
        let mut windows = Vec::new();
        let mut all = Vec::new();
        for w in g.get("windows")?.as_array()? {
            let mut win = Window::new(
                w.get("label")?.as_str()?,
                w.get("remaining")?.as_f64()? as f32,
            )
            .resets(w.get("resets_at").and_then(parse_time));
            win.length = w
                .get("length_secs")
                .and_then(Value::as_u64)
                .map(Duration::from_secs);
            if w.get("off").and_then(Value::as_bool) == Some(true) {
                win = win.off();
            }
            all.push(win.clone());
            // A full window stays (it is full either way); the others have a new quota.
            if win.resets_at.is_none_or(|t| t > now) || win.idle(now) {
                windows.push(win);
            }
        }
        if crate::model::renewed(&all, now) {
            windows.retain(|w| !w.off);
        }
        if !windows.is_empty() {
            groups.push(Group {
                note: None,
                tip: None,
                name: g.get("name")?.as_str()?.to_string(),
                windows,
            });
        }
    }
    let account = v.get("account").and_then(Value::as_str).map(str::to_string);
    (!groups.is_empty()).then_some((groups, saved, account))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(now: DateTime<Utc>) -> Vec<Group> {
        vec![Group {
            note: None,
            tip: None,
            name: "Gemini".into(),
            windows: vec![
                Window::new("5 horas", 0.67)
                    .resets(Some(now + D::hours(2)))
                    .length_mins(300),
            ],
        }]
    }

    #[test]
    fn the_reading_keeps_the_id_of_its_account() {
        let now = Utc::now();
        let v = with_id(encode(&groups(now), None, None, now), Some("0123abcd"));
        assert!(decode(&v, now, None).is_some());
        assert_eq!(id_of(&v).as_deref(), Some("0123abcd"));
        // A file written before ids were kept has none: nothing is learnt from it.
        assert_eq!(id_of(&encode(&groups(now), None, None, now)), None);
    }

    #[test]
    fn round_trip() {
        let now = Utc::now();
        let (g, saved, account) =
            decode(&encode(&groups(now), Some("ana"), None, now), now, None).unwrap();
        assert_eq!(account.as_deref(), Some("ana"));
        assert_eq!(g[0].name, "Gemini");
        assert!((g[0].windows[0].remaining - 0.67).abs() < 1e-4);
        assert_eq!(g[0].windows[0].length, Some(Duration::from_secs(300 * 60)));
        assert_eq!(saved.timestamp(), now.timestamp());
    }

    #[test]
    fn one_lease_at_a_time() {
        let key = format!("test-lease-{}", std::process::id());
        let first = lease(&key, Duration::from_secs(60)).unwrap();
        assert!(lease(&key, Duration::from_secs(60)).is_none());
        // A lease older than its lifetime is taken over.
        let second = lease(&key, Duration::ZERO).unwrap();
        std::mem::forget(first);
        drop(second);
        assert!(lease(&key, Duration::from_secs(60)).is_some());
    }

    #[test]
    fn an_old_reading_is_kept_minus_the_windows_that_reset() {
        let now = Utc::now();
        let mut two = groups(now);
        two[0].windows.push(
            Window::new("Semanal", 0.4)
                .resets(Some(now + D::days(3)))
                .length_mins(10_080),
        );
        let v = encode(&two, Some("ana"), None, now);
        // Days later the 5 h window has reset; the weekly one has not.
        let (g, saved, who) = decode(&v, now + D::hours(40), None).unwrap();
        assert_eq!(g[0].windows.len(), 1);
        assert_eq!(g[0].windows[0].label, "Semanal");
        assert_eq!(saved.timestamp(), now.timestamp());
        assert_eq!(who.as_deref(), Some("ana"));
        // Nothing left once every window has reset, and a clock set far back is refused.
        assert!(decode(&v, now + D::days(4), None).is_none());
        assert!(decode(&v, now - D::hours(1), None).is_none());
        // A window that was full stays through its reset: it is full either way.
        let full = vec![Group {
            note: None,
            tip: None,
            name: "Argon".into(),
            windows: vec![
                Window::new("5 horas", 1.0)
                    .resets(Some(now + D::hours(5)))
                    .length_mins(300),
            ],
        }];
        let (g, ..) = decode(&encode(&full, None, None, now), now + D::hours(9), None).unwrap();
        assert_eq!(g[0].windows.len(), 1);
    }

    #[test]
    fn a_reading_made_under_another_sign_in_is_not_shown() {
        let now = Utc::now();
        let mine = crate::fit::opaque("acct-a");
        let v = encode(&groups(now), None, Some(&mine), now);
        assert!(decode(&v, now, Some(&mine)).is_some());
        assert!(decode(&v, now, Some(&crate::fit::opaque("acct-b"))).is_none());
        // A source that cannot tell its sign-in before reading accepts any reading.
        assert!(decode(&v, now, None).is_some());
        // An older file with no fingerprint is not trusted once the sign-in is known.
        let old = encode(&groups(now), None, None, now);
        assert!(decode(&old, now, Some(&mine)).is_none());
        // The id itself is not in the file.
        assert!(!v.to_string().contains("acct-a"));
    }

    #[test]
    fn a_reading_made_after_a_switch_is_not_shown_to_the_account_found_at_launch() {
        let now = Utc::now();
        let (a, b) = (crate::fit::opaque("acct-a"), crate::fit::opaque("acct-b"));
        // Launched as A, then read as B: back to A, the record is B's alone.
        let v = record(&groups(now), None, Some(&b), now);
        assert!(decode(&v, now, Some(&a)).is_none());
        assert!(decode(&v, now, Some(&b)).is_some());
        assert_eq!(id_of(&v), Some(b));
    }

    #[test]
    fn a_stored_reading_shows_no_identifier_in_streamer_mode() {
        use crate::ui::streamer_tests::{drawn, found, rounds};
        let now = Utc::now();
        let restore = |g: &[Group], who: Option<&str>| {
            let (groups, _, who) = decode(&encode(g, who, None, now), now, None).unwrap();
            (groups, who)
        };
        for raw in rounds(&restore) {
            for lang in [crate::i18n::Lang::Pt, crate::i18n::Lang::En] {
                let texts = drawn(raw.clone(), lang, 11.0);
                assert_eq!(found(&texts, &[]), Vec::<String>::new(), "{lang:?}");
            }
        }
    }
}
