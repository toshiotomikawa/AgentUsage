//! Fictional readings for `--demo`: lets anyone try the UI without signing in to anything.

use crate::fit::{Fit, Shift};
use crate::model::{Account, Group, Provider, Reading, Window};
use chrono::{Duration, Utc};

fn w(label: &str, remaining: f32, resets_in_mins: i64, len_mins: u64) -> Window {
    Window::new(label, remaining)
        .resets(Some(Utc::now() + Duration::minutes(resets_in_mins)))
        .length_mins(len_mins)
}

/// A weekly bar that has learnt what one full 5-hour window costs it.
fn fit(mut week: Window, share: f32, shift: Option<(Shift, f32)>) -> Window {
    week.fit = Some(Fit {
        left: Some(week.remaining / share),
        share,
        shift,
    });
    week
}

fn one(windows: Vec<Window>) -> Reading {
    Reading::Ok(vec![Group {
        note: None,
        tip: None,
        name: String::new(),
        windows,
    }])
}

pub fn accounts() -> Vec<Account> {
    let acc = |key: &str, provider, title: Option<&str>, account: Option<&str>, reading| Account {
        key: key.into(),
        provider,
        title: title.map(str::to_string),
        account: account.map(str::to_string),
        reading,
        // Never read, so a demo left open does not turn outdated.
        fetched_at: None,
        error: None,
        note: None,
    };
    vec![
        acc(
            "claude-0",
            Provider::Claude,
            None,
            Some("personal"),
            one(vec![
                // Low but on pace (green); the work account's 5 h bar is behind pace (amber).
                w("5 horas", 0.30, 90, 300),
                fit(w("Semanal", 0.81, 6 * 1440 + 360, 10_080), 0.17, None),
            ]),
        ),
        acc(
            "claude-1",
            Provider::Claude,
            None,
            Some("work"),
            one(vec![
                w("5 horas", 0.42, 240, 300),
                // Each window costs this account more of the week than it used to.
                fit(
                    w("Semanal", 0.18, 2 * 1440, 10_080),
                    0.09,
                    Some((Shift::Faster, 0.06)),
                ),
            ]),
        ),
        acc(
            "codex",
            Provider::Codex,
            None,
            None,
            one(vec![
                w("5 horas", 1.0, 299, 300),
                w("Semanal", 0.37, 4 * 1440 + 18 * 60, 10_080),
            ]),
        ),
        acc(
            "cursor",
            Provider::Cursor,
            None,
            None,
            one(vec![w("Semanal", 0.0, 2 * 1440 + 21 * 60, 10_080)]),
        ),
        acc(
            "opencode",
            Provider::OpenCode,
            None,
            None,
            one(vec![
                w("5 horas", 1.0, 296, 300),
                w("Semanal", 0.53, 26 * 60, 10_080),
                w("Mensal", 0.07, 7 * 1440 + 360, 43_200),
            ]),
        ),
        acc(
            "antigravity",
            Provider::Antigravity,
            None,
            None,
            Reading::Ok(vec![
                Group {
                    note: None,
                    tip: None,
                    name: "Gemini".into(),
                    windows: vec![
                        w("5 horas", 0.99, 297, 300),
                        w("Semanal", 0.66, 23 * 60 + 53, 10_080),
                    ],
                },
                Group {
                    note: None,
                    tip: None,
                    name: "Claude & GPT".into(),
                    windows: vec![
                        w("5 horas", 1.0, 300, 300),
                        w("Semanal", 0.50, 3 * 1440 + 22 * 60, 10_080),
                    ],
                },
                Group {
                    note: None,
                    tip: None,
                    name: "Gemini 4 Argon".into(),
                    windows: vec![w("Semanal", 0.87, 5 * 1440 + 6 * 60, 10_080)],
                },
            ]),
        ),
    ]
}

/// The demo as it looks when readings are not fresh (`--demo --failed`): Antigravity is signed
/// out and a Claude account and Cursor failed to read, all last read 3 h 20 min ago (a 5-hour
/// window of Antigravity and Cursor's only window have reset since); OpenCode was read 40 min ago
/// and no read has failed yet.
pub fn failed() -> Vec<Account> {
    let read = Utc::now() - Duration::minutes(200);
    let mut out = accounts();
    for a in &mut out {
        let why = match a.key.as_str() {
            "antigravity" => "sem login — entre no agy",
            "claude-1" => "claude não respondeu",
            "cursor" => "sem conexão",
            "opencode" => {
                a.fetched_at = Some(Utc::now() - Duration::minutes(40));
                continue;
            }
            _ => continue,
        };
        a.fetched_at = Some(read);
        a.error = Some(why.into());
        if let Reading::Ok(groups) = &mut a.reading {
            match a.key.as_str() {
                "antigravity" => groups[0].windows[0] = w("5 horas", 0.30, -60, 300),
                // Its 5-hour window reset since the last reading: awaiting a reading.
                "claude-1" => groups[0].windows[0] = w("5 horas", 0.30, -30, 300),
                "cursor" => groups[0].windows[0] = w("Semanal", 0.40, -30, 10_080),
                _ => {}
            }
        }
    }
    out
}
