//! Read-only snapshot of the readings for a companion phone app.
//!
//! Listens on 127.0.0.1 only (never on a network interface, so Windows asks nothing). To reach it
//! from a phone, publish the port to a private network yourself, e.g.
//! `tailscale serve --bg --http=47321 http://127.0.0.1:47321`. Only percentages, reset times and
//! labels are served; logins and tokens never are.

use crate::model::{Account, Reading};
use crate::poller::Shared;
use crate::prefs::Prefs;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn start(port: u16, shared: Arc<Mutex<Shared>>) {
    if port == 0 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("share".into())
        .spawn(move || {
            // Right after an update the old process may still hold the port for a moment.
            let mut listener = None;
            for _ in 0..20 {
                if let Ok(l) = TcpListener::bind(("127.0.0.1", port)) {
                    listener = Some(l);
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            let Some(listener) = listener else {
                eprintln!("porta {port} ocupada; o app do celular fica sem dados");
                return;
            };
            for stream in listener.incoming().flatten() {
                let shared = shared.clone();
                let _ = std::thread::Builder::new()
                    .name("share-conn".into())
                    .spawn(move || {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            serve(stream, &shared)
                        }));
                    });
            }
        });
}

fn serve(mut stream: TcpStream, shared: &Mutex<Shared>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut buf = [0u8; 4096];
    let mut len = 0;
    while len < buf.len() {
        match stream.read(&mut buf[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => len += n,
        }
        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split(' ');
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let path = path.split('?').next().unwrap_or("");
    let (status, body) = if method == "GET" && (path == "/usage" || path == "/usage.json") {
        let accounts = shared
            .lock()
            .map(|s| s.accounts.clone())
            .unwrap_or_default();
        let prefs = Prefs::load();
        let accounts = crate::model::visible(&accounts, &prefs.shown);
        ("200 OK", snapshot(&accounts, &prefs.hidden).to_string())
    } else {
        ("404 Not Found", "{}".to_string())
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}

pub fn snapshot(accounts: &[Account], hidden: &[String]) -> Value {
    let en = crate::i18n::Lang::En;
    let cards: Vec<Value> = crate::model::merge_claude(accounts, chrono::Utc::now())
        .iter()
        .filter(|a| !hidden.contains(&a.key))
        .map(|a| {
            // `ok` stays `ok` for numbers kept through a failed read: the phone app draws the
            // numbers for it and only a message for any other state. `failed`, `age_secs` and
            // the notes say they are not fresh.
            let (state, message, groups) = match &a.reading {
                Reading::Loading => ("loading", None, Vec::new()),
                Reading::Unavailable(r) => ("unavailable", Some(r.clone()), Vec::new()),
                Reading::Ok(g) => ("ok", a.error.clone(), g.clone()),
            };
            let failed = a.error.is_some() || groups.iter().any(|g| g.tip.is_some());
            let age = a
                .fetched_at
                .map(|t| (chrono::Utc::now() - t).num_seconds().max(0));
            json!({
                "key": a.key,
                "provider": a.provider.name(),
                "title": a.title(),
                "account": a.account,
                "state": state,
                "message": message,
                "message_en": message.as_deref().map(|m| en.data(m)),
                "fetched_at": a.fetched_at.map(|t| t.to_rfc3339()),
                "failed": failed,
                "age_secs": age,
                "note": a.note,
                "note_en": a.note.as_deref().map(|n| en.data(n)),
                "groups": groups.iter().map(|g| json!({
                    "name": g.name,
                    "name_en": en.data(&g.name),
                    "failed": g.tip.is_some(),
                    "note": g.note,
                    "note_en": g.note.as_deref().map(|n| en.data(n)),
                    "message": g.tip,
                    "message_en": g.tip.as_deref().map(|n| en.data(n)),
                    // A window awaiting a reading has no level to send.
                    "windows": g.windows.iter().filter(|w| !w.awaiting).map(|w| {
                        let mut v = json!({
                            "label": w.label,
                            "label_en": en.data(&w.label),
                            "remaining": w.remaining,
                            "resets_at": w.resets_at.map(|t| t.to_rfc3339()),
                            "length_secs": w.length.map(|d| d.as_secs()),
                        });
                        if w.off {
                            v["off"] = true.into();
                            v["note"] = crate::model::OFF_NOTE.into();
                            v["note_en"] = en.data(crate::model::OFF_NOTE).into();
                        }
                        v
                    }).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "version": 1, "now": chrono::Utc::now().to_rfc3339(), "cards": cards })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_off_window_says_so_and_levels_keep_their_decimals() {
        use crate::model::{Group, Window};
        let mut account = crate::demo::accounts().swap_remove(0);
        account.provider = crate::model::Provider::Antigravity;
        account.reading = Reading::Ok(vec![Group {
            name: "Claude & GPT".into(),
            note: None,
            tip: None,
            windows: vec![
                Window::new("5 horas", 1.0).length_mins(300).off(),
                Window::new("Semanal", 0.9345).length_mins(10_080),
            ],
        }]);
        let snap = snapshot(&[account], &[]);
        let w = &snap["cards"][0]["groups"][0]["windows"];
        assert_eq!(w[0]["off"], true);
        assert_eq!(w[0]["remaining"], 0.0);
        assert_eq!(w[0]["note"], "Desligado até a renovação semanal");
        assert_eq!(w[0]["note_en"], "Off until weekly reset");
        assert!(w[1].get("off").is_none());
        assert!((w[1]["remaining"].as_f64().unwrap() - 0.9345).abs() < 1e-6);
    }

    #[test]
    fn snapshot_has_no_secrets_and_respects_hidden() {
        let accs = crate::demo::accounts();
        let all = snapshot(&accs, &[]);
        let n = all["cards"].as_array().unwrap().len();
        assert!(n > 0);
        let key = all["cards"][0]["key"].as_str().unwrap().to_string();
        let fewer = snapshot(&accs, &[key]);
        assert_eq!(fewer["cards"].as_array().unwrap().len(), n - 1);
        let text = all.to_string().to_lowercase();
        assert!(!text.contains("token") && !text.contains("credential"));
    }

    #[test]
    fn a_kept_reading_is_marked_with_its_age_and_why() {
        let accs = crate::demo::failed();
        let snap = snapshot(&accs, &[]);
        let card = |key: &str| {
            snap["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["key"] == key)
                .unwrap()
                .clone()
        };
        // Numbers still drawn by the phone app (`ok`), flagged as not fresh.
        let agy = card("antigravity");
        assert_eq!(agy["state"], "ok");
        assert_eq!(agy["failed"], true);
        assert!(agy["age_secs"].as_i64().unwrap() >= 200 * 60);
        assert!(agy["note_en"].as_str().unwrap().ends_with(" ago"));
        assert_eq!(agy["message_en"], "not signed in — sign in with agy");
        // A Claude account says it on its own group.
        let claude = card("claude");
        assert_eq!(claude["failed"], true);
        assert!(
            claude["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["failed"] == true && g["note_en"].as_str().unwrap().ends_with(" ago"))
        );
        // A card that read well says nothing.
        let fine = card("codex");
        assert_eq!(fine["failed"], false);
        assert!(fine["note"].is_null());
    }

    #[test]
    fn a_failed_claude_group_with_every_window_reset_is_still_flagged() {
        use crate::model::{Account, Group, Provider, Reading};
        let now = chrono::Utc::now();
        let acc = Account {
            key: "c".into(),
            provider: Provider::Claude,
            title: None,
            account: Some("a".into()),
            reading: Reading::Ok(vec![Group {
                note: None,
                tip: None,
                name: "x".into(),
                windows: vec![
                    crate::model::Window::new("5 horas", 0.2)
                        .resets(Some(now - chrono::Duration::minutes(60)))
                        .length_mins(300),
                ],
            }]),
            fetched_at: Some(now - chrono::Duration::minutes(200)),
            error: Some("claude não respondeu".into()),
            note: None,
        };
        let snap = snapshot(&[acc], &[]);
        let card = &snap["cards"][0];
        assert_eq!(card["failed"], true);
        assert_eq!(card["groups"][0]["failed"], true);
        assert_eq!(card["groups"][0]["message"], "claude não respondeu");
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    use crate::model::{Group, Provider, Window};

    fn account(key: &str, provider: Provider, name: Option<&str>) -> Account {
        Account {
            key: key.into(),
            provider,
            title: None,
            account: name.map(Into::into),
            reading: Reading::Ok(vec![Group {
                name: String::new(),
                windows: vec![Window::new("Semanal", 0.5).length_mins(10_080)],
                note: None,
                tip: None,
            }]),
            fetched_at: Some(chrono::Utc::now()),
            error: None,
            note: None,
        }
    }

    #[test]
    fn hiding_works_on_the_merged_card_not_on_a_single_folder() {
        let accs = [
            account("c1", Provider::Claude, Some("account-1")),
            account("c2", Provider::Claude, Some("account-2")),
            account("codex", Provider::Codex, None),
        ];
        let keys = |hidden: &[String]| -> Vec<String> {
            snapshot(&accs, hidden)["cards"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["key"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(keys(&[]), ["codex", "claude"]);
        assert_eq!(keys(&["claude".into()]), ["codex"]);
        assert_eq!(keys(&["c1".into()]), ["codex", "claude"]);
        let all = snapshot(&accs, &[]);
        let merged = &all["cards"][1];
        assert_eq!(merged["groups"].as_array().unwrap().len(), 2);
        assert_eq!(merged["state"], "ok");
        assert_eq!(merged["failed"], false);
    }
}
